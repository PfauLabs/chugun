use chugun_action::bytes::split_once;

/// Removes the time field of a libtest summary line and the thread id of a panic line. Both
/// differ between two runs of an equal test.
#[must_use]
pub(crate) fn normalize(output: &[u8]) -> Vec<u8> {
    const MARK: &[u8] = b"; finished in ";
    let mut out = Vec::with_capacity(output.len());
    for raw in output.split_inclusive(|b| *b == b'\n') {
        let line = &strip_thread_id(raw);
        let summary = line.starts_with(b"test result: ");
        match split_once(line, MARK).filter(|_| summary) {
            Some((counts, _)) => {
                out.extend_from_slice(counts);
                if line.ends_with(b"\n") {
                    out.push(b'\n');
                }
            }
            None => out.extend_from_slice(line),
        }
    }
    out
}

fn strip_thread_id(line: &[u8]) -> Vec<u8> {
    const OPEN: &[u8] = b"' (";
    const CLOSE: &[u8] = b") panicked at ";
    if line.starts_with(b"thread '")
        && let Some((name, rest)) = split_once(line, OPEN)
        && let Some((id, place)) = split_once(rest, CLOSE)
        && id.iter().all(u8::is_ascii_digit)
    {
        return [name, b"' panicked at ", place].concat();
    }
    line.to_vec()
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn the_time_of_a_summary_line_goes_and_other_lines_stay() {
        let fast = b"running 1 test\ntest a ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        let slow = b"running 1 test\ntest a ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.52s\n";
        assert_eq!(normalize(fast), normalize(slow));
        assert!(
            String::from_utf8(normalize(fast))
                .unwrap()
                .contains("0 filtered out\n")
        );
        assert_ne!(
            normalize(b"test b ... FAILED\n"),
            normalize(b"test b ... ok\n")
        );
        let a = b"\nthread 'x' (123) panicked at src/a.rs:1:2:\nboom\n";
        let b = b"\nthread 'x' (9) panicked at src/a.rs:1:2:\nboom\n";
        assert_eq!(normalize(a), normalize(b));
        assert_ne!(
            normalize(a),
            normalize(b"\nthread 'y' (9) panicked at src/a.rs:1:2:\nboom\n")
        );
        let text = b"a line says finished in 3s\n";
        assert_eq!(normalize(text), text);
    }
}
