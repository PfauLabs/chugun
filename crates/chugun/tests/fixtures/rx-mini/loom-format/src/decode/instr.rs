use super::reader::{DecodeError, Reader};
use crate::document::{BinaryOp, Builtin, Instr, UnaryOp};

type Res<T> = Result<T, DecodeError>;

#[derive(Clone, Copy, Debug)]
pub struct Counts {
    pub state: usize,
    pub functions: usize,
    pub exprs: usize,
}

pub fn read_expr_code(r: &mut Reader<'_>, counts: Counts) -> Res<Vec<Instr>> {
    let n = r.uint(4096)?;
    r.charge_instructions(n)?;
    let mut code = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        code.push(read_instr(r, counts)?);
    }
    for (pc, instr) in code.iter().enumerate() {
        if let Instr::Jump(target) | Instr::JumpIfFalse(target) = instr
            && (*target <= pc || *target > code.len())
        {
            return Err(r.fail("bad jump target"));
        }
    }
    Ok(code)
}

fn read_instr(r: &mut Reader<'_>, counts: Counts) -> Res<Instr> {
    let op = r.u8()?;
    match op {
        0 => Ok(Instr::Push(r.value()?)),
        1 => Ok(Instr::Slot(r.index(counts.state)?)),
        2 => Ok(Instr::Local(r.uint(255)?)),
        3 => Ok(Instr::Field(r.string()?)),
        4 => Ok(Instr::Index),
        5 => match r.u8()? {
            0 => Ok(Instr::Unary(UnaryOp::Not)),
            1 => Ok(Instr::Unary(UnaryOp::Neg)),
            _ => Err(r.fail("bad unary")),
        },
        6 => {
            let raw = r.u8()?;
            BinaryOp::from_raw(raw)
                .map(Instr::Binary)
                .ok_or_else(|| r.fail("bad binary"))
        }
        7 => Ok(Instr::Jump(r.uint(4096)?)),
        8 => Ok(Instr::JumpIfFalse(r.uint(4096)?)),
        9 => read_call(r),
        10 => Ok(Instr::Concat(r.uint(4096)?)),
        11 => Ok(Instr::MakeList(r.uint(4096)?)),
        12 => read_make_record(r),
        13 => {
            let function = r.index(counts.functions)?;
            let argc = r.u8()?;
            bounded_argc(r, argc, 16)?;
            Ok(Instr::Host(function, argc))
        }
        14 => {
            let function = r.index(counts.exprs)?;
            let argc = r.u8()?;
            bounded_argc(r, argc, 64)?;
            Ok(Instr::Apply(function, argc))
        }
        15 => read_each(r, counts),
        16 if r.version() >= 8 => {
            let n = r.u8()?;
            bounded_argc(r, n, 64)?;
            Ok(Instr::Frame(n))
        }
        17 if r.version() >= 8 => {
            let local = r.u8()?;
            if local >= 64 {
                return Err(r.fail("bad store"));
            }
            Ok(Instr::Store(local))
        }
        _ => Err(r.fail("bad instr")),
    }
}

const fn bounded_argc(r: &Reader<'_>, argc: u8, max: u8) -> Res<()> {
    if argc > max {
        Err(r.fail("too many arguments"))
    } else {
        Ok(())
    }
}

fn read_call(r: &mut Reader<'_>) -> Res<Instr> {
    let raw = r.u8()?;
    let known = raw < Builtin::COUNT
        && (r.version() >= 7 || raw < Builtin::FIRST_V7)
        && (r.version() >= 8 || raw < Builtin::FIRST_V8);
    if !known {
        return Err(r.fail("bad builtin"));
    }
    Ok(Instr::Call(Builtin(raw), r.u8()?))
}

fn read_make_record(r: &mut Reader<'_>) -> Res<Instr> {
    let n = r.uint(256)?;
    let mut keys = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        keys.push(r.string()?);
    }
    Ok(Instr::MakeRecord(keys.into()))
}

fn read_each(r: &mut Reader<'_>, counts: Counts) -> Res<Instr> {
    let op = r.u8()?;
    if op > 12 || (op == 12 && r.version() < 7) {
        return Err(r.fail("bad each op"));
    }
    let function = r.index(counts.exprs)?;
    Ok(Instr::Each(op, function, r.u8()?))
}

