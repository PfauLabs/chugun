use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::thread;

use crate::coord::SlotHandover;

/// Variables that a tool gets in addition to ours.
pub type Env = [(OsString, OsString)];

pub struct Run {
    pub code: Option<i32>,
    pub stdout: Option<Vec<u8>>,
    pub stderr: Option<Vec<u8>>,
}

/// Stays with a tool while it runs.
pub trait Attend {
    /// Changes how the tool starts.
    fn prepare(&self, command: &mut Command);
    /// Runs on the thread that started the tool, and ends when the tool does.
    ///
    /// # Errors
    /// Returns an error when the tool can still run.
    fn follow(&self, child: &mut Child) -> io::Result<()>;
}

/// Runs a tool and copies its output to ours while it runs, so the caller sees progress
/// messages at the same time as with the plain tool. The tool reads `stdin` as its standard input.
/// The tool inherits `handover` and keeps the slot behind it. The copy closes after the spawn.
/// The tool gets the variables of `env` in addition to ours. `before_line` sees each complete line of standard error before the caller does.
/// `attendant` stays with the tool.
///
/// # Errors
/// Returns an error when the tool cannot be started.
pub fn tee(
    program: &OsString,
    args: &[OsString],
    env: &Env,
    stdin: Stdio,
    handover: SlotHandover,
    before_line: &(dyn Fn(&[u8]) + Sync),
    attendant: Option<&dyn Attend>,
) -> io::Result<Run> {
    let mut command = tool(program, args, env);
    if let Some(attendant) = attendant {
        attendant.prepare(&mut command);
    }
    let forwarding = Forward::Live(before_line);
    run(command, stdin, handover, forwarding, attendant)
}

/// Runs a tool like `tee` but forwards nothing. The caller decides what reaches the output.
/// `prepare` can change how the tool starts.
///
/// # Errors
/// Returns an error when the tool cannot be started.
pub fn capture(
    program: &OsString,
    args: &[OsString],
    env: &Env,
    stdin: Stdio,
    handover: SlotHandover,
    prepare: fn(&mut Command),
) -> io::Result<Run> {
    let mut command = tool(program, args, env);
    prepare(&mut command);
    run(command, stdin, handover, Forward::Held, None)
}

fn tool(program: &OsString, args: &[OsString], env: &Env) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .envs(env.iter().map(|(name, value)| (name, value)));
    command
}

/// Whether the output of the tool reaches the caller while the tool runs.
#[derive(Clone, Copy)]
enum Forward<'a> {
    Live(&'a (dyn Fn(&[u8]) + Sync)),
    Held,
}

fn run(
    mut command: Command,
    stdin: Stdio,
    handover: SlotHandover,
    forwarding: Forward<'_>,
    attendant: Option<&dyn Attend>,
) -> io::Result<Run> {
    let mut child = command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    drop(handover);
    crate::coord::trace::event(format_args!("spawn"));
    let (out, err) = (child.stdout.take(), child.stderr.take());
    thread::scope(|scope| {
        let silent: &(dyn Fn(&[u8]) + Sync) = &|_| {};
        let (live, before_line) = match forwarding {
            Forward::Live(before_line) => (true, before_line),
            Forward::Held => (false, silent),
        };
        let out = out.map(|s| scope.spawn(move || forward(s, live.then(io::stdout), silent)));
        let err = err.map(|s| scope.spawn(move || forward(s, live.then(io::stderr), before_line)));
        if let Some(attendant) = attendant {
            attendant.follow(&mut child)?;
        }
        let status = child.wait()?;
        let collect = |h: Option<thread::ScopedJoinHandle<'_, Option<Vec<u8>>>>| h?.join().ok()?;
        Ok(Run {
            code: status.code(),
            stdout: collect(out),
            stderr: collect(err),
        })
    })
}

fn forward<W: Write>(
    from: impl Read,
    mut to: Option<W>,
    before_line: &dyn Fn(&[u8]),
) -> Option<Vec<u8>> {
    let mut from = BufReader::new(from);
    let mut seen = Vec::new();
    let mut line = Vec::new();
    loop {
        let chunk = from.fill_buf().ok()?;
        if chunk.is_empty() {
            return Some(seen);
        }
        seen.extend_from_slice(chunk);
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            line.extend_from_slice(part);
            if let Some(whole) = line.strip_suffix(b"\n") {
                before_line(whole);
                line.clear();
            }
        }
        if let Some(to) = to.as_mut() {
            // Best effort: a closed terminal must not lose the captured bytes.
            let _ = to.write_all(chunk).and_then(|()| to.flush());
        }
        let taken = chunk.len();
        from.consume(taken);
    }
}

/// Lowers the priority of this process, and each program that it starts inherits it. A program
/// such as `taskpolicy -b cargo` would strip the `DYLD_*` variables from the environment of
/// Cargo, so the key of its compiles would differ from the key of the calls of the user.
///
/// # Errors
/// Returns an error when the system refuses the change.
pub fn in_background() -> io::Result<()> {
    chugun_store::os::lower_priority()?;
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        let status = Command::new("/usr/sbin/taskpolicy")
            .args(["-b", "-p", &pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("taskpolicy: {status}")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Write};
    use std::sync::Mutex;

    use super::forward;

    /// Gives one byte at a time, so each line ends in its own read.
    struct Slow<'a>(&'a [u8]);

    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some((first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            buf[0] = *first;
            self.0 = rest;
            Ok(1)
        }
    }

    struct Sink<'a>(&'a Mutex<Vec<String>>);

    impl Write for Sink<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let text = String::from_utf8_lossy(bytes).into_owned();
            self.0.lock().unwrap().push(text);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_line_reaches_the_hook_before_its_end_reaches_the_caller() {
        let events = Mutex::new(Vec::new());
        let hook = |line: &[u8]| {
            let line = String::from_utf8_lossy(line).into_owned();
            events.lock().unwrap().push(format!("hook {line}"));
        };
        let seen = forward(Slow(b"a\nb\nc"), Some(Sink(&events)), &hook);
        assert_eq!(seen.as_deref(), Some(&b"a\nb\nc"[..]));
        assert_eq!(
            *events.lock().unwrap(),
            ["a", "hook a", "\n", "b", "hook b", "\n", "c"]
        );
    }
}
