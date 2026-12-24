use super::instr::Counts;
use super::reader::{DecodeError, Reader};
use crate::document::{ActionOp, AwaitBranch, AwaitTail, TimerKind, TimerTarget};

type Res<T> = Result<T, DecodeError>;

const MAX_ACTION_DEPTH: usize = 16;
const ACTION_LOCALS: usize = 255;

#[derive(Clone, Copy, Debug)]
pub struct ActionCounts {
    pub base: Counts,
    pub actions: usize,
}

pub fn read_ops(r: &mut Reader<'_>, c: ActionCounts, depth: usize) -> Res<Vec<ActionOp>> {
    if depth >= MAX_ACTION_DEPTH {
        return Err(r.fail("actions too deep"));
    }
    let n = r.uint(1024)?;
    r.charge_instructions(n)?;
    let mut ops = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        ops.push(read_op(r, c, depth)?);
    }
    Ok(ops)
}

fn expr_list(r: &mut Reader<'_>, c: ActionCounts, max: usize) -> Res<Vec<usize>> {
    let n = r.uint(max)?;
    let mut list = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        list.push(r.index(c.base.exprs)?);
    }
    Ok(list)
}

fn read_op(r: &mut Reader<'_>, c: ActionCounts, depth: usize) -> Res<ActionOp> {
    let (state, exprs) = (c.base.state, c.base.exprs);
    let op = r.u8()?;
    match op {
        0 => Ok(ActionOp::Set {
            slot: r.index(state)?,
            expr: r.index(exprs)?,
        }),
        1 => Ok(ActionOp::Append {
            slot: r.index(state)?,
            expr: r.index(exprs)?,
        }),
        2 => Ok(ActionOp::Remove {
            slot: r.index(state)?,
            index: r.index(exprs)?,
        }),
        3 => Ok(ActionOp::Toggle {
            slot: r.index(state)?,
        }),
        4 => {
            let name = r.string()?;
            Ok(ActionOp::Emit {
                name,
                args: expr_list(r, c, 64)?.into(),
            })
        }
        5 => Ok(ActionOp::SetField {
            slot: r.index(state)?,
            index: r.index(exprs)?,
            field: r.string()?,
            expr: r.index(exprs)?,
        }),
        6 => {
            let millis = u32::try_from(r.uint(60_000)?).map_err(|_| r.fail("bad duration"))?;
            Ok(ActionOp::Animate {
                millis,
                ops: read_ops(r, c, depth.saturating_add(1))?.into(),
            })
        }
        7 => {
            let cond = r.index(exprs)?;
            let then = read_ops(r, c, depth.saturating_add(1))?;
            Ok(ActionOp::IfElse {
                cond,
                then: then.into(),
                otherwise: read_ops(r, c, depth.saturating_add(1))?.into(),
            })
        }
        8 => {
            let function = r.index(c.base.functions)?;
            Ok(ActionOp::Host {
                function,
                args: expr_list(r, c, 16)?.into(),
            })
        }
        9 => Ok(ActionOp::Bind {
            expr: r.index(exprs)?,
        }),
        10 => Ok(ActionOp::SetLocal {
            index: r.uint(ACTION_LOCALS)?,
            expr: r.index(exprs)?,
        }),
        11 => Ok(ActionOp::SetIndex {
            slot: r.index(state)?,
            index: r.index(exprs)?,
            expr: r.index(exprs)?,
        }),
        12 if r.version() >= 7 => read_timer(r, c, depth),
        13 if r.version() >= 7 => Ok(ActionOp::CancelTimer {
            expr: r.index(exprs)?,
        }),
        14 if r.version() >= 7 => read_await_host(r, c),
        15 if r.version() >= 7 => Ok(ActionOp::Jump {
            action: r.index(c.actions)?,
        }),
        16 if r.version() >= 8 => read_await_group(r, c),
        _ => Err(r.fail("bad action op")),
    }
}

fn read_timer(r: &mut Reader<'_>, c: ActionCounts, depth: usize) -> Res<ActionOp> {
    let kind = match r.u8()? {
        0 => TimerKind::After,
        1 => TimerKind::Every,
        2 => TimerKind::Debounce,
        3 => TimerKind::Throttle,
        _ => return Err(r.fail("bad timer kind")),
    };
    let delay = r.index(c.base.exprs)?;
    let key = optional_index(r, c.base.exprs)?;
    if key.is_some() != matches!(kind, TimerKind::Debounce | TimerKind::Throttle) {
        return Err(r.fail("bad timer key"));
    }
    let target = match r.u8()? {
        0 => TimerTarget::Discard,
        1 => TimerTarget::Bind,
        2 => TimerTarget::Local(r.uint(ACTION_LOCALS)?),
        3 => TimerTarget::State(r.index(c.base.state)?),
        _ => return Err(r.fail("bad timer target")),
    };
    Ok(ActionOp::Timer {
        kind,
        key,
        delay,
        target,
        ops: read_ops(r, c, depth.saturating_add(1))?.into(),
    })
}

fn optional_index(r: &mut Reader<'_>, max: usize) -> Res<Option<usize>> {
    Ok(r.uint(max)?.checked_sub(1))
}

fn read_await_tail(r: &mut Reader<'_>, c: ActionCounts) -> Res<AwaitTail> {
    Ok(AwaitTail {
        timeout: optional_index(r, c.base.exprs)?,
        result_local: optional_index(r, ACTION_LOCALS)?,
        resume: optional_index(r, c.actions)?,
        catch_local: optional_index(r, ACTION_LOCALS)?,
        on_error: optional_index(r, c.actions)?,
    })
}

fn read_await_host(r: &mut Reader<'_>, c: ActionCounts) -> Res<ActionOp> {
    let function = r.index(c.base.functions)?;
    let args = expr_list(r, c, 16)?.into();
    Ok(ActionOp::AwaitHost {
        function,
        args,
        tail: read_await_tail(r, c)?,
    })
}

fn read_await_group(r: &mut Reader<'_>, c: ActionCounts) -> Res<ActionOp> {
    let mode = r.u8()?;
    let count = r.uint(8)?;
    if mode > 1 || count < 2 {
        return Err(r.fail("bad await group"));
    }
    let mut branches = Vec::with_capacity(count.min(r.remaining()));
    for _ in 0..count {
        let function = r.index(c.base.functions)?;
        branches.push(AwaitBranch {
            function,
            args: expr_list(r, c, 16)?.into(),
        });
    }
    Ok(ActionOp::AwaitGroup {
        race: mode == 1,
        branches: branches.into(),
        tail: read_await_tail(r, c)?,
    })
}

