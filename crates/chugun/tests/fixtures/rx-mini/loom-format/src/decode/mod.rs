mod action;
mod instr;
mod reader;
mod tree;
mod vector;


pub use reader::{DecodeError, Limits};

use action::{ActionCounts, read_ops};
use instr::{Counts, read_expr_code};
use reader::Reader;

use crate::document::{Action, Document, Expr, Handler, MAX_FORMAT_VERSION, Source, StateSlot};
use crate::value::Value;
use crate::vector::Vector;

use std::rc::Rc;

const MAGIC: &[u8; 4] = b"LOOM";

type Res<T> = Result<T, DecodeError>;

pub fn decode(bytes: &[u8], limits: &Limits) -> Res<Document> {
    if bytes.len() > limits.max_bytes {
        return Err(DecodeError {
            offset: 0,
            message: "too large",
        });
    }
    let header = bytes.get(..4).filter(|h| *h == MAGIC);
    let version_bytes = bytes.get(4..6);
    let (Some(_), Some([lo, hi])) = (header, version_bytes) else {
        return Err(DecodeError {
            offset: 0,
            message: "bad magic",
        });
    };
    let version = u16::from(*lo) | (u16::from(*hi) << 8);
    let mut r = Reader::new(bytes, 6, version, limits.clone());
    if version == 0 || version > MAX_FORMAT_VERSION {
        return Err(r.fail("unsupported version"));
    }
    r.read_strings()?;
    if version >= 6 {
        r.read_shapes()?;
    }
    read_document(&mut r, version)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Names {
    Plain,
    Dotted,
}

fn valid_name(name: &str, limit: usize, names: Names) -> bool {
    let chars = name.chars().count();
    let body_ok = name
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || (names == Names::Dotted && c == '.'));
    chars > 0 && chars <= limit && body_ok && (names == Names::Plain || name.contains('.'))
}

fn read_document(r: &mut Reader<'_>, version: u16) -> Res<Document> {
    let title = r.string()?;
    let state = read_state(r)?;
    let functions = read_functions(r, version)?;
    let counts = Counts {
        state: state.len(),
        functions: functions.len(),
        exprs: 0,
    };
    let exprs = read_exprs(r, counts)?;
    let counts = Counts {
        exprs: exprs.len(),
        ..counts
    };
    let actions = read_actions(r, counts)?;
    let nodes = tree::read_nodes(r, counts, actions.len())?;
    let root = r.index(nodes.len().max(1))?;
    let handlers = read_handlers(r, version, actions.len())?;
    let (sources, meta) = read_sources(r, version, counts)?;
    let vectors = read_vectors(r, version)?;
    let mut actions = actions;
    read_exclusive(r, version, &mut actions)?;
    if nodes.is_empty() {
        return Err(r.fail("no nodes"));
    }
    if r.remaining() != 0 {
        return Err(r.fail("trailing bytes"));
    }
    tree::validate_tree(r, &nodes, root)?;
    Ok(Document {
        version,
        title,
        state: state.into(),
        functions: functions.into(),
        exprs: exprs.into(),
        actions: actions.into(),
        nodes: nodes.into(),
        root,
        handlers: handlers.into(),
        sources: sources.into(),
        meta,
        vectors: vectors.into_iter().map(Rc::new).collect(),
    })
}

fn read_state(r: &mut Reader<'_>) -> Res<Vec<StateSlot>> {
    let n = r.uint(4096)?;
    let mut state = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        let name = r.string()?;
        state.push(StateSlot {
            name,
            initial: r.value()?,
        });
    }
    Ok(state)
}

fn read_functions(r: &mut Reader<'_>, version: u16) -> Res<Vec<String>> {
    let mut functions = Vec::new();
    if version >= 2 {
        let n = r.uint(1024)?;
        for _ in 0..n {
            let name = r.string()?;
            if !valid_name(&name, 128, Names::Dotted) {
                return Err(r.fail("bad function name"));
            }
            functions.push(name);
        }
    }
    Ok(functions)
}

fn read_exprs(r: &mut Reader<'_>, counts: Counts) -> Res<Vec<Expr>> {
    let n = r.uint(r.limits.max_exprs)?;
    let counts = Counts { exprs: n, ..counts };
    let mut exprs = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        let code = read_expr_code(r, counts)?;
        exprs.push(Expr { code: code.into() });
    }
    Ok(exprs)
}

fn read_actions(r: &mut Reader<'_>, counts: Counts) -> Res<Vec<Action>> {
    let n = r.uint(r.limits.max_exprs)?;
    let c = ActionCounts {
        base: counts,
        actions: n,
    };
    let mut actions = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        actions.push(Action {
            ops: read_ops(r, c, 0)?.into(),
            exclusive: false,
        });
    }
    Ok(actions)
}

fn read_handlers(r: &mut Reader<'_>, version: u16, actions: usize) -> Res<Vec<Handler>> {
    let mut handlers = Vec::new();
    if version >= 3 {
        let n = r.uint(256)?;
        for _ in 0..n {
            let name = r.string()?;
            if !valid_name(&name, 64, Names::Plain) {
                return Err(r.fail("bad handler name"));
            }
            let parameters = r.uint(16)?;
            handlers.push(Handler {
                name,
                parameters,
                action: r.index(actions)?,
            });
        }
    }
    Ok(handlers)
}

fn read_sources(
    r: &mut Reader<'_>,
    version: u16,
    counts: Counts,
) -> Res<(Vec<Source>, crate::value::Record)> {
    let mut sources = Vec::new();
    let mut meta = crate::value::Record::new();
    if version >= 4 {
        let n = r.uint(64)?;
        for _ in 0..n {
            let slot = r.index(counts.state)?;
            let function = r.index(counts.functions)?;
            let argc = r.uint(16)?;
            let mut arg_exprs = Vec::new();
            for _ in 0..argc {
                arg_exprs.push(r.index(counts.exprs)?);
            }
            sources.push(Source {
                slot,
                function,
                args: arg_exprs.into(),
            });
        }
        match r.value()? {
            Value::Record(m) if m.len() <= 64 => meta = Rc::unwrap_or_clone(m),
            Value::Record(_) => return Err(r.fail("too much meta")),
            Value::Null
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Double(_)
            | Value::Str(_)
            | Value::List(_) => return Err(r.fail("bad meta")),
        }
    }
    Ok((sources, meta))
}

fn read_vectors(r: &mut Reader<'_>, version: u16) -> Res<Vec<Vector>> {
    if version >= 5 {
        vector::read_vectors(r)
    } else {
        Ok(Vec::new())
    }
}

fn read_exclusive(r: &mut Reader<'_>, version: u16, actions: &mut [Action]) -> Res<()> {
    if version >= 7 && r.remaining() > 0 {
        let n = r.uint(actions.len())?;
        for _ in 0..n {
            let index = r.index(actions.len())?;
            if let Some(a) = actions.get_mut(index) {
                a.exclusive = true;
            }
        }
    }
    Ok(())
}
