use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::iter;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Interpreter scripts in the command lines of the ancestors of this process. The policy check
/// of a fenced exec looks up such a script, and a fence that does not grant it kills each exec.
///
/// # Errors
/// Returns an error when the list of processes cannot be read.
pub fn ancestor_scripts() -> io::Result<Vec<PathBuf>> {
    let out = Command::new("/bin/ps")
        .args(["-ax", "-o", "pid=,ppid=,command="])
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let rows: Vec<(u32, u32, &str)> = text
        .lines()
        .filter_map(|l| {
            let (child, rest) = l.trim_start().split_once(' ')?;
            let (parent, command) = rest.trim_start().split_once(' ')?;
            Some((child.parse().ok()?, parent.parse().ok()?, command))
        })
        .collect();
    let mut chain = Vec::new();
    let mut current = std::process::id();
    for _ in 0..64 {
        let Some(&(_, parent, command)) = rows.iter().find(|r| r.0 == current) else {
            break;
        };
        chain.push((current, command));
        if parent <= 1 {
            break;
        }
        current = parent;
    }
    let cwds = cwds_of(chain.iter().map(|(pid, _)| *pid));
    let mut found = Vec::new();
    for (pid, command) in chain {
        for path in scripts_in(command, cwds.get(&pid).map(PathBuf::as_path)) {
            if !found.contains(&path) {
                found.push(path);
            }
        }
    }
    Ok(found)
}

/// A path may hold spaces, and `ps` does not quote them, so each run of tokens is a candidate.
fn scripts_in(command: &str, cwd: Option<&Path>) -> Vec<PathBuf> {
    const MAX_TOKENS: usize = 48;
    let tokens: Vec<&str> = command
        .split_whitespace()
        .skip(1)
        .take(MAX_TOKENS)
        .collect();
    let mut out = Vec::new();
    let mut rest = tokens.as_slice();
    while let [first, tail @ ..] = rest {
        let mut candidate = String::new();
        out.extend(iter::once(first).chain(tail).find_map(|token| {
            if !candidate.is_empty() {
                candidate.push(' ');
            }
            candidate.push_str(token);
            script(&candidate, cwd)
        }));
        rest = tail;
    }
    out
}

/// The working directory of each process. A relative script path in a command line is
/// relative to it. One `lsof` call answers for all processes, because each call costs tens of
/// milliseconds.
#[cfg(not(target_os = "linux"))]
fn cwds_of(pids: impl Iterator<Item = u32>) -> HashMap<u32, PathBuf> {
    let list: Vec<String> = pids.map(|p| p.to_string()).collect();
    let mut cwds = HashMap::new();
    if list.is_empty() {
        return cwds;
    }
    let Ok(out) = std::process::Command::new("/usr/sbin/lsof")
        .args(["-a", "-d", "cwd", "-Fn", "-p", &list.join(",")])
        .output()
    else {
        return cwds;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut pid = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(p), Some(path)) = (pid, line.strip_prefix('n')) {
            cwds.entry(p).or_insert_with(|| PathBuf::from(path));
        }
    }
    cwds
}

/// The working directory of each process. A relative script path in a command line is
/// relative to it.
#[cfg(target_os = "linux")]
fn cwds_of(pids: impl Iterator<Item = u32>) -> HashMap<u32, PathBuf> {
    pids.filter_map(|pid| Some((pid, fs::read_link(format!("/proc/{pid}/cwd")).ok()?)))
        .collect()
}

fn script(token: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    if token.starts_with('-') {
        return None;
    }
    let given = Path::new(token);
    let full = match cwd {
        Some(dir) if given.is_relative() => dir.join(given),
        _ => given.to_path_buf(),
    };
    let path = fs::canonicalize(full).ok()?;
    let mut head = [0u8; 2];
    fs::File::open(&path).ok()?.read_exact(&mut head).ok()?;
    (head == *b"#!").then_some(path)
}

#[cfg(test)]
mod tests {
    use super::scripts_in;

    #[test]
    fn a_script_path_with_spaces_is_found_and_a_plain_file_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let spaced = dir.path().join("a b").join("c d");
        std::fs::create_dir_all(&spaced).unwrap();
        let script = spaced.join("run.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let plain = spaced.join("data.txt");
        std::fs::write(&plain, "x\n").unwrap();
        let command = format!("/bin/bash {} --flag {}", script.display(), plain.display());
        assert_eq!(
            scripts_in(&command, None),
            vec![script.canonicalize().unwrap()]
        );
        let relative = "/bin/bash run.sh";
        assert_eq!(
            scripts_in(relative, Some(&spaced)),
            vec![script.canonicalize().unwrap()]
        );
    }
}
