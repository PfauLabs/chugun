use super::instr::Counts;
use super::reader::{DecodeError, Reader};
use crate::document::{Node, NodeKind, Prop, PropKey, PropValue};

type Res<T> = Result<T, DecodeError>;

pub fn read_nodes(r: &mut Reader<'_>, counts: Counts, actions: usize) -> Res<Vec<Node>> {
    let n = r.uint(r.limits.max_nodes)?;
    let mut nodes = Vec::with_capacity(n.min(r.remaining()));
    for _ in 0..n {
        let kind = NodeKind::from_raw(r.u8()?).ok_or_else(|| r.fail("bad node kind"))?;
        let locals = r.u8()?;
        let props = read_props(r, counts, actions)?;
        let child_count = r.uint(n)?;
        let mut children = Vec::with_capacity(child_count.min(r.remaining()));
        for _ in 0..child_count {
            children.push(r.index(n)?);
        }
        nodes.push(Node {
            kind,
            locals,
            props: props.into(),
            children: children.into(),
        });
    }
    Ok(nodes)
}

fn read_props(r: &mut Reader<'_>, counts: Counts, actions: usize) -> Res<Vec<Prop>> {
    let n = r.uint(64)?;
    let mut props = Vec::with_capacity(n);
    for _ in 0..n {
        let raw = r.u8()?;
        if raw >= PropKey::COUNT {
            return Err(r.fail("bad prop key"));
        }
        let value = match r.u8()? {
            0 => PropValue::Constant(r.value()?),
            1 => PropValue::Expr(r.index(counts.exprs)?),
            2 => PropValue::Binding(r.index(counts.state)?),
            3 => PropValue::Action(r.index(actions)?),
            _ => return Err(r.fail("bad prop tag")),
        };
        props.push(Prop {
            key: PropKey(raw),
            value,
        });
    }
    Ok(props)
}

pub fn validate_tree(r: &Reader<'_>, nodes: &[Node], root: usize) -> Res<()> {
    let mut seen = vec![false; nodes.len()];
    let mut stack = vec![(root, 0usize)];
    *seen.get_mut(root).ok_or_else(|| r.fail("bad root"))? = true;
    while let Some((n, depth)) = stack.pop() {
        let node = nodes.get(n).ok_or_else(|| r.fail("bad node"))?;
        for &c in &node.children {
            let slot = seen.get_mut(c).ok_or_else(|| r.fail("bad child"))?;
            if *slot {
                return Err(r.fail("node graph is not a tree"));
            }
            if depth >= r.limits.max_depth {
                return Err(r.fail("tree too deep"));
            }
            *slot = true;
            stack.push((c, depth.saturating_add(1)));
        }
    }
    Ok(())
}
