use std::borrow::Borrow;
use std::fmt;
use std::rc::Rc;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(String),
    List(Vec<Self>),
    Record(Rc<Record>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RowKey {
    Int(i64),
    Bool(bool),
    Double(u64),
    Str(Box<str>),
}

const TWO_32: f64 = 4_294_967_296.0;

#[must_use]
pub fn i64_to_f64(v: i64) -> f64 {
    let high = i32::try_from(v >> 32).unwrap_or(0);
    let low = u32::try_from(v & 0xFFFF_FFFF).unwrap_or(0);
    f64::from(high).mul_add(TWO_32, f64::from(low))
}

#[must_use]
pub fn usize_to_f64(v: usize) -> f64 {
    i64::try_from(v).map_or(f64::MAX, i64_to_f64)
}

#[must_use]
pub fn f64_to_i64(d: f64) -> Option<i64> {
    let t = d.trunc();
    if !t.is_finite() || t.abs() >= 9.2e18 {
        return None;
    }
    format!("{t:.0}").parse().ok()
}

impl From<Record> for Value {
    fn from(mut record: Record) -> Self {
        record.shrink_to_fit();
        Self::Record(Rc::new(record))
    }
}

impl Value {
    #[must_use]
    pub fn str(s: impl Into<String>) -> Self {
        Self::Str(s.into())
    }

    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(i) => *i != 0,
            Self::Double(d) => d.partial_cmp(&0.0).is_none_or(std::cmp::Ordering::is_ne),
            Self::Str(s) => !s.is_empty(),
            Self::List(l) => !l.is_empty(),
            Self::Record(r) => !r.is_empty(),
        }
    }

    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(i64_to_f64(*i)),
            Self::Double(d) => Some(*d),
            Self::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Self::Str(s) => s.trim().parse().ok(),
            Self::Null | Self::List(_) | Self::Record(_) => None,
        }
    }

    #[must_use]
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            Self::Double(d) => f64_to_i64(*d),
            Self::Bool(b) => Some(i64::from(*b)),
            Self::Str(s) => s.trim().parse().ok(),
            Self::Null | Self::List(_) | Self::Record(_) => None,
        }
    }

    #[must_use]
    pub fn into_row_key(self) -> Option<RowKey> {
        match self {
            Self::Int(i) => Some(RowKey::Int(i)),
            Self::Bool(b) => Some(RowKey::Bool(b)),
            Self::Double(d) if d.is_finite() => Some(RowKey::Double((d + 0.0).to_bits())),
            Self::Str(s) => Some(RowKey::Str(s.into_boxed_str())),
            Self::Null | Self::Double(_) | Self::List(_) | Self::Record(_) => None,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            Self::Null
            | Self::Bool(_)
            | Self::Int(_)
            | Self::Double(_)
            | Self::List(_)
            | Self::Record(_) => None,
        }
    }

    #[must_use]
    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(l) => Some(l),
            Self::Null
            | Self::Bool(_)
            | Self::Int(_)
            | Self::Double(_)
            | Self::Str(_)
            | Self::Record(_) => None,
        }
    }

    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Bool(b) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Double(d) => match f64_to_i64(*d) {
                Some(i) if d.fract().abs() < f64::EPSILON && d.abs() < 1e15 => i.to_string(),
                _ => d.to_string(),
            },
            Self::Str(s) => s.clone(),
            Self::List(l) => {
                let parts: Vec<String> = l.iter().map(Self::text).collect();
                format!("[{}]", parts.join(", "))
            }
            Self::Record(r) => {
                let parts: Vec<String> = r
                    .iter()
                    .map(|(k, v)| format!("{k}: {}", v.text()))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
        }
    }

    #[must_use]
    pub fn nodes(&self) -> usize {
        match self {
            Self::List(l) => l.iter().map(Self::nodes).sum::<usize>().saturating_add(1),
            Self::Record(r) => r.values().map(Self::nodes).sum::<usize>().saturating_add(1),
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Double(_) | Self::Str(_) => 1,
        }
    }
}

const _: () = assert!(size_of::<Value>() <= 32, "Value must stay within 32 bytes");

#[derive(Clone, Default, PartialEq)]
pub struct Record(Vec<(String, Value)>);

impl Record {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    fn find<Q: Ord + ?Sized>(&self, key: &Q) -> Result<usize, usize>
    where
        String: Borrow<Q>,
    {
        self.0.binary_search_by(|(k, _)| k.borrow().cmp(key))
    }

    #[must_use]
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&Value>
    where
        String: Borrow<Q>,
    {
        let at = self.find(key).ok()?;
        self.0.get(at).map(|(_, v)| v)
    }

    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut Value>
    where
        String: Borrow<Q>,
    {
        let at = self.find(key).ok()?;
        self.0.get_mut(at).map(|(_, v)| v)
    }

    #[must_use]
    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        String: Borrow<Q>,
    {
        self.find(key).is_ok()
    }

    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        match self.find(key.as_str()) {
            Ok(at) => self
                .0
                .get_mut(at)
                .map(|(_, old)| std::mem::replace(old, value)),
            Err(at) => {
                self.0.insert(at, (key, value));
                None
            }
        }
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&String, &Value)> + ExactSizeIterator {
        self.0.iter().map(|(k, v)| (k, v))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &String> + ExactSizeIterator {
        self.0.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator {
        self.0.iter().map(|(_, v)| v)
    }

    fn shrink_to_fit(&mut self) {
        self.0.shrink_to_fit();
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl FromIterator<(String, Value)> for Record {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Self {
        let mut entries: Vec<(String, Value)> = iter.into_iter().collect();
        entries.reverse();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries.dedup_by(|later, kept| later.0 == kept.0);
        Self(entries)
    }
}

impl<const N: usize> From<[(String, Value); N]> for Record {
    fn from(entries: [(String, Value); N]) -> Self {
        entries.into_iter().collect()
    }
}

impl<'a> IntoIterator for &'a Record {
    type Item = (&'a String, &'a Value);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'a, (String, Value)>,
        fn(&'a (String, Value)) -> (&'a String, &'a Value),
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|(k, v)| (k, v))
    }
}
