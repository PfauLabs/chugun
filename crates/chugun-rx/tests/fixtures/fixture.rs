use std::collections::HashMap;

pub struct Counter {
    pub count: u32,
}

impl Counter {
    pub fn bump(&mut self, by: u32) -> u32 {
        self.count += by;
        self.count
    }
}

pub trait Named {
    fn name(&self) -> String;
}

impl Named for Counter {
    fn name(&self) -> String {
        format!("counter {}", self.count)
    }
}

pub fn run() -> usize {
    let mut counter = Counter { count: 1 };
    let mut total = 0;
    total = counter.bump(2) + total;
    let mut map: HashMap<u32, String> = HashMap::new();
    map.insert(total, counter.name());
    println!("{}", map.len());
    map.len()
}

#[unsafe(no_mangle)]
pub extern "C" fn exported_entry() -> u32 {
    7
}
