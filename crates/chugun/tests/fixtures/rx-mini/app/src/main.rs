use loom_format::{Limits, Record, Value, decode};

struct Tally {
    seen: usize,
    failed: usize,
}

impl Tally {
    fn record(&mut self, ok: bool) {
        self.seen += 1;
        if !ok {
            self.failed += 1;
        }
    }
}

fn describe(value: &Value) -> String {
    match value.as_str() {
        Some(text) => format!("text {text}"),
        None => value.text(),
    }
}

fn main() {
    let limits = Limits::default();
    let mut tally = Tally { seen: 0, failed: 0 };
    for input in [&b""[..], &b"LOOM"[..]] {
        tally.record(decode(input, &limits).is_ok());
    }
    let mut row = Record::default();
    row.insert("n".to_owned(), Value::str("x"));
    let total = row.iter().count() + tally.seen;
    println!("{} {total} {}", describe(&Value::str("a")), tally.failed);
}
