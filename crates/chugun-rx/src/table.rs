//! Rows that a key finds and that keep the order in which they came.

use std::collections::HashMap;
use std::hash::Hash;

use chugun_facts::codec::TooLong;
use chugun_facts::model::NONE;

pub struct Table<K, V> {
    rows: HashMap<K, (usize, V)>,
}

impl<K: Eq + Hash, V> Table<K, V> {
    pub fn new() -> Self {
        Self {
            rows: HashMap::new(),
        }
    }

    /// The row of `key` with its place. `new` makes the row when the key has none.
    pub fn row(&mut self, key: K, new: impl FnOnce() -> V) -> (u32, &mut V) {
        let next = self.rows.len();
        let (at, row) = self.rows.entry(key).or_insert_with(|| (next, new()));
        // `into_rows` refuses a table that has such a place.
        (u32::try_from(*at).unwrap_or(NONE), row)
    }

    /// # Errors
    /// Returns an error when a place does not fit a `u32` below `NONE`.
    pub fn into_rows(self) -> Result<Vec<V>, TooLong> {
        if u32::try_from(self.rows.len()).is_ok_and(|n| n < NONE) {
            let mut rows: Vec<(usize, V)> = self.rows.into_values().collect();
            rows.sort_unstable_by_key(|(at, _)| *at);
            Ok(rows.into_iter().map(|(_, row)| row).collect())
        } else {
            Err(TooLong)
        }
    }
}
