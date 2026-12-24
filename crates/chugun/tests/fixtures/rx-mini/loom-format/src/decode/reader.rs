use std::fmt;

use crate::value::{Record, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub offset: usize,
    pub message: &'static str,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "loomb decode error at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for DecodeError {}

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_nodes: usize,
    pub max_exprs: usize,
    pub max_strings: usize,
    pub max_collection: usize,
    pub max_depth: usize,
    pub max_shapes: usize,
    pub max_string_bytes: usize,
    pub max_value_nodes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 16 << 20,
            max_nodes: 200_000,
            max_exprs: 200_000,
            max_strings: 200_000,
            max_collection: 100_000,
            max_depth: 64,
            max_shapes: 16_384,
            max_string_bytes: 1 << 20,
            max_value_nodes: 1 << 20,
        }
    }
}

impl Limits {
    #[must_use]
    pub fn bundled() -> Self {
        Self {
            max_depth: 128,
            ..Self::default()
        }
    }
}

#[derive(Debug)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    version: u16,
    pub limits: Limits,
    strings: Vec<String>,
    shapes: Vec<Vec<String>>,
    value_budget: usize,
    instr_budget: usize,
    depth: usize,
}

type Res<T> = Result<T, DecodeError>;

impl<'a> Reader<'a> {
    pub const fn new(bytes: &'a [u8], start: usize, version: u16, limits: Limits) -> Self {
        let budget = limits.max_value_nodes;
        Self {
            bytes,
            pos: start,
            version,
            limits,
            strings: Vec::new(),
            shapes: Vec::new(),
            value_budget: budget,
            instr_budget: budget,
            depth: 0,
        }
    }

    pub const fn version(&self) -> u16 {
        self.version
    }

    pub const fn fail(&self, message: &'static str) -> DecodeError {
        DecodeError {
            offset: self.pos,
            message,
        }
    }

    pub const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub const fn charge_instructions(&mut self, count: usize) -> Res<()> {
        match self.instr_budget.checked_sub(count) {
            Some(left) => {
                self.instr_budget = left;
                Ok(())
            }
            None => Err(self.fail("too many instructions")),
        }
    }

    pub fn u8(&mut self) -> Res<u8> {
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| self.fail("unexpected end"))?;
        self.pos = self.pos.saturating_add(1);
        Ok(b)
    }

    pub fn raw(&mut self, len: usize) -> Res<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| self.fail("length overflow"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| self.fail("unexpected end"))?;
        self.pos = end;
        Ok(slice)
    }

    pub fn f32(&mut self) -> Res<f32> {
        let bytes: [u8; 4] = self
            .raw(4)?
            .try_into()
            .map_err(|_| self.fail("unexpected end"))?;
        Ok(f32::from_le_bytes(bytes))
    }

    pub fn u32_be(&mut self) -> Res<u32> {
        let bytes: [u8; 4] = self
            .raw(4)?
            .try_into()
            .map_err(|_| self.fail("unexpected end"))?;
        Ok(u32::from_be_bytes(bytes))
    }

    pub fn varint(&mut self) -> Res<u64> {
        let mut result = 0u64;
        let mut shift = 0u32;
        loop {
            let b = self.u8()?;
            if shift == 63 && b > 1 {
                return Err(self.fail("varint overflow"));
            }
            result |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift = shift.saturating_add(7);
            if shift > 63 {
                return Err(self.fail("varint too long"));
            }
        }
    }

    pub fn uint(&mut self, max: usize) -> Res<usize> {
        let v = self.varint()?;
        usize::try_from(v)
            .ok()
            .filter(|n| *n <= max)
            .ok_or_else(|| self.fail("value over limit"))
    }

    pub fn sint(&mut self) -> Res<i64> {
        let v = self.varint()?;
        let magnitude = i64::try_from(v >> 1).map_err(|_| self.fail("integer overflow"))?;
        Ok(if v & 1 == 1 { !magnitude } else { magnitude })
    }

    pub fn index(&mut self, below: usize) -> Res<usize> {
        let v = self.uint(usize::MAX)?;
        if v < below {
            Ok(v)
        } else {
            Err(self.fail("index out of range"))
        }
    }

    pub fn read_strings(&mut self) -> Res<()> {
        let count = self.uint(self.limits.max_strings)?;
        let max_len = self.bytes.len().min(self.limits.max_string_bytes);
        for _ in 0..count {
            let len = self.uint(max_len)?;
            let raw = self.raw(len)?;
            let text = std::str::from_utf8(raw).map_err(|_| self.fail("bad utf8"))?;
            self.strings.push(text.to_owned());
        }
        Ok(())
    }

    pub fn read_shapes(&mut self) -> Res<()> {
        let count = self.uint(self.limits.max_shapes)?;
        let mut keys_left = self.limits.max_strings;
        for _ in 0..count {
            let n = self.uint(self.limits.max_collection)?;
            keys_left = keys_left
                .checked_sub(n)
                .filter(|_| n > 0)
                .ok_or_else(|| self.fail("bad shape"))?;
            let mut keys: Vec<String> = Vec::new();
            for _ in 0..n {
                let key = self.string()?;
                if keys.last().is_some_and(|last| *last >= key) {
                    return Err(self.fail("shape keys not sorted"));
                }
                keys.push(key);
            }
            self.shapes.push(keys);
        }
        Ok(())
    }

    pub fn string(&mut self) -> Res<String> {
        let i = self.uint(usize::MAX)?;
        self.strings
            .get(i)
            .cloned()
            .ok_or_else(|| self.fail("string index out of range"))
    }

    pub fn double(&mut self) -> Res<f64> {
        let raw = self.raw(8)?;
        let mut bits = [0u8; 8];
        bits.copy_from_slice(raw);
        Ok(f64::from_le_bytes(bits))
    }

    pub fn value(&mut self) -> Res<Value> {
        self.value_budget = self
            .value_budget
            .checked_sub(1)
            .ok_or_else(|| self.fail("too many constant values"))?;
        self.depth = self.depth.saturating_add(1);
        let out = if self.depth > self.limits.max_depth {
            Err(self.fail("value too deep"))
        } else {
            self.value_body()
        };
        self.depth = self.depth.saturating_sub(1);
        out
    }

    fn value_body(&mut self) -> Res<Value> {
        Ok(match self.u8()? {
            0 => Value::Null,
            1 => Value::Bool(false),
            2 => Value::Bool(true),
            3 => Value::Int(self.sint()?),
            4 => Value::Double(self.double()?),
            5 => Value::Str(self.string()?),
            6 => {
                let n = self.uint(self.limits.max_collection)?;
                let mut items = Vec::with_capacity(n.min(self.remaining()));
                for _ in 0..n {
                    items.push(self.value()?);
                }
                Value::List(items)
            }
            7 => {
                let n = self.uint(self.limits.max_collection)?;
                let mut record = Record::new();
                for _ in 0..n {
                    let key = self.string()?;
                    record.insert(key, self.value()?);
                }
                Value::from(record)
            }
            8 => self.shaped_record()?,
            _ => return Err(self.fail("bad value tag")),
        })
    }

    fn shaped_record(&mut self) -> Res<Value> {
        let index = self.index(self.shapes.len())?;
        let keys = self
            .shapes
            .get(index)
            .cloned()
            .ok_or_else(|| self.fail("shape index out of range"))?;
        let mut record = Record::new();
        for key in keys {
            record.insert(key, self.value()?);
        }
        Ok(Value::from(record))
    }
}

