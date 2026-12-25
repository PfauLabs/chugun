//! The setting `build.rustc-wrapper` in the configuration files of Cargo.

use std::fs;
use std::path::{Path, PathBuf};

use chugun_action::error::{Context, Error, Result};
use chugun_action::files::{present, read_if_present};
use chugun_store::os;
use toml_edit::{DocumentMut, Item, Table, value};

/// The file of a `.cargo` directory. Cargo reads the name without an extension first.
fn file_in(dir: &Path) -> PathBuf {
    let old = dir.join("config");
    if old.is_file() {
        old
    } else {
        dir.join("config.toml")
    }
}

/// The file with the settings of the user.
///
/// # Errors
/// Returns an error when neither `CARGO_HOME` nor `HOME` is set.
pub fn of_user() -> Result<PathBuf> {
    let home = match std::env::var_os("CARGO_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => std::env::home_dir()
            .ok_or_else(|| Error::new("HOME is not set"))?
            .join(".cargo"),
    };
    Ok(file_in(&home))
}

/// The files that Cargo reads for a build in `cwd`, the strongest one first.
///
/// # Errors
/// Returns an error when the file of the user has no known place.
pub fn for_build_in(cwd: &Path) -> Result<Vec<PathBuf>> {
    let above = cwd.ancestors().map(|dir| file_in(&dir.join(".cargo")));
    let mut files: Vec<PathBuf> = above.collect();
    let user = of_user()?;
    if !files.contains(&user) {
        files.push(user);
    }
    Ok(files)
}

fn read(file: &Path) -> Result<DocumentMut> {
    let text = read_if_present(file).context(file.display())?;
    let parsed = text.unwrap_or_default().parse::<DocumentMut>();
    parsed.map_err(|e| Error::new(format!("{}: {e}", file.display())))
}

fn wrapper_in(document: &DocumentMut) -> Option<&str> {
    document.get("build")?.get("rustc-wrapper")?.as_str()
}

/// The wrapper that the file sets.
///
/// # Errors
/// Returns an error when the file exists and is not TOML that chugun can read.
pub fn wrapper(file: &Path) -> Result<Option<String>> {
    Ok(wrapper_in(&read(file)?).map(str::to_owned))
}

/// Sets the wrapper, or removes it for `None`. The rest of the file keeps its text.
///
/// # Errors
/// Returns an error when the file cannot be read or replaced. It then stays as it was.
pub fn set_wrapper(file: &Path, wrapper: Option<&str>) -> Result<()> {
    let mut document = read(file)?;
    let build = document.entry("build").or_insert(Item::Table(Table::new()));
    let build = build
        .as_table_like_mut()
        .ok_or_else(|| Error::new(format!("{}: `build` is not a table", file.display())))?;
    match wrapper {
        Some(path) => build.insert("rustc-wrapper", value(path)),
        None => build.remove("rustc-wrapper"),
    };
    if build.is_empty() {
        document.remove("build");
    }
    replace(file, &document.to_string())
}

fn replace(file: &Path, text: &str) -> Result<()> {
    // The file can be a link into a directory of dotfiles, and the link has to stay.
    let there = present(os::canonical(file)).context(file.display())?;
    let file = there.unwrap_or_else(|| file.to_path_buf());
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).context(dir.display())?;
    }
    let new = file.with_extension(format!("chugun-{}", std::process::id()));
    let written = fs::write(&new, text)
        .and_then(|()| match fs::metadata(&file) {
            Ok(old) => fs::set_permissions(&new, old.permissions()),
            Err(_) => Ok(()),
        })
        .and_then(|()| fs::rename(&new, &file));
    if written.is_err() {
        // Best effort: the error of the write goes to the caller.
        let _ = fs::remove_file(&new);
    }
    written.context(file.display())
}
