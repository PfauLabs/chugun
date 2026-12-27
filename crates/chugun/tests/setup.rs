use chugun_store::os;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::symlink_file as symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    /// A copy of chugun outside every build directory, and a home of Cargo with `config`.
    fn new(config: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::copy(env!("CARGO_BIN_EXE_chugun"), dir.path().join("chugun")).unwrap();
        let fixture = Self { dir };
        if let Some(text) = config {
            fs::create_dir_all(fixture.path("home")).unwrap();
            fs::write(fixture.config(), text).unwrap();
        }
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        os::canonical(self.dir.path()).unwrap().join(name)
    }

    fn config(&self) -> PathBuf {
        self.path("home").join("config.toml")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.config()).unwrap()
    }

    fn command(&self, chugun: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(chugun);
        command
            .args(args)
            .current_dir(self.path(""))
            .env("CARGO_HOME", self.path("home"))
            .env("CHUGUN_STORE", self.path("store"))
            .env_remove("RUSTC_WRAPPER")
            .env_remove("CARGO_BUILD_RUSTC_WRAPPER");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(&self.path("chugun"), args).output().unwrap()
    }

    fn line(&self) -> String {
        // TOML takes a text with backslashes as it is only in single quotes.
        let quote = if cfg!(windows) { '\'' } else { '"' };
        format!(
            "rustc-wrapper = {quote}{}{quote}",
            self.path("chugun").display()
        )
    }
}

fn said(out: &Output) -> String {
    let (stdout, stderr) = (&out.stdout, &out.stderr);
    String::from_utf8_lossy(stdout).into_owned() + &String::from_utf8_lossy(stderr)
}

#[test]
fn init_adds_one_line_and_remove_takes_it_out() {
    let text = "# mine\n[build]\njobs = 4 # four\n\n[net]\noffline = true\n";
    let f = Fixture::new(Some(text));
    #[cfg(unix)]
    fs::set_permissions(
        f.config(),
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let before = os::mode_bits(&fs::metadata(f.config()).unwrap());
    assert!(f.run(&["init"]).status.success());
    let line = f.line();
    let expected = text.replace("# four\n", &format!("# four\n{line}\n"));
    assert_eq!(f.text(), expected);
    assert_eq!(os::mode_bits(&fs::metadata(f.config()).unwrap()), before);
    assert!(said(&f.run(&["init"])).contains("already uses"));
    assert_eq!(f.text(), expected);
    assert!(f.run(&["init", "--remove"]).status.success());
    assert_eq!(f.text(), text);
}

#[test]
fn init_works_without_a_file_and_through_a_link() {
    let f = Fixture::new(None);
    assert!(f.run(&["init"]).status.success());
    assert_eq!(f.text(), format!("[build]\n{}\n", f.line()));

    let f = Fixture::new(Some("[net]\noffline = true\n"));
    fs::rename(f.config(), f.path("dotfile")).unwrap();
    symlink(f.path("dotfile"), f.config()).unwrap();
    assert!(f.run(&["init"]).status.success());
    assert!(fs::symlink_metadata(f.config()).unwrap().is_symlink());
    let text = fs::read_to_string(f.path("dotfile")).unwrap();
    assert!(text.contains(&f.line()), "{text}");
}

#[test]
fn init_changes_nothing_that_it_does_not_understand() {
    for text in [
        "[build]\nrustc-wrapper = \"sccache\"\n",
        "build = 3\n",
        "[build\n",
    ] {
        let f = Fixture::new(Some(text));
        let out = f.run(&["init"]);
        assert_eq!(out.status.code(), Some(1), "{}", said(&out));
        f.run(&["init", "--remove"]);
        assert_eq!(f.text(), text);
    }
    let f = Fixture::new(None);
    fs::write(f.path(".cargo-lock"), "").unwrap();
    let out = f.run(&["init"]);
    assert!(said(&out).contains("is in the build directory"));
    assert!(!f.config().exists());
}

#[test]
fn doctor_names_the_wrapper_and_sees_a_hit() {
    let f = Fixture::new(None);
    let out = f.run(&["doctor"]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(said(&out).contains("wrapper: none"));
    assert!(said(&out).contains("got every unit that chugun stores"));
    assert!(
        !f.path("store").exists(),
        "the test uses a store of its own"
    );

    f.run(&["init"]);
    let mut other = f.command(&f.path("chugun"), &["doctor"]);
    let out = other.env("RUSTC_WRAPPER", "sccache").output().unwrap();
    assert!(said(&out).contains("sccache is not chugun, from RUSTC_WRAPPER"));
    let out = f.run(&["doctor"]);
    let config = f.config().display().to_string();
    assert!(said(&out).contains(&config), "{}", said(&out));
}

#[test]
fn init_keeps_a_stable_link_from_path_or_invocation() {
    let f = Fixture::new(None);
    let profile = f.path("profile");
    fs::create_dir_all(&profile).unwrap();
    let link = profile.join("chugun");
    symlink(f.path("chugun"), &link).unwrap();

    let quote = if cfg!(windows) { '\'' } else { '"' };
    let expected = format!("rustc-wrapper = {quote}{}{quote}", link.display());

    let out = f
        .command(&f.path("chugun"), &["init"])
        .env("PATH", &profile)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(f.text(), format!("[build]\n{expected}\n"));

    assert!(f.run(&["init", "--remove"]).status.success());

    let out = f
        .command(&link, &["init"])
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(f.text(), format!("[build]\n{expected}\n"));
}
