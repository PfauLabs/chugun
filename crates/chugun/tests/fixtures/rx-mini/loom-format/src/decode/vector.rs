use super::Res;
use super::reader::Reader;
use crate::vector::{Vector, VectorClip, VectorGradient, VectorNode, VectorPaint, Verb};

const MAX_NODES: usize = 50_000;
const MAX_POINTS: usize = 1_000_000;
const MAX_STOPS: usize = 256;
const MAX_DEPTH: usize = 48;
const MAX_GRADIENTS: usize = 4_096;
const MAX_CLIPS: usize = 4_096;
const MAX_DASH: usize = 32;
const MAX_VECTORS: usize = 4_096;
const MAX_INDEX: usize = 0x7fff_ffff;
const COORDINATE_LIMIT: f32 = 1e7;

pub fn read_vectors(r: &mut Reader<'_>) -> Res<Vec<Vector>> {
    let count = r.uint(MAX_VECTORS)?;
    let mut nodes_left = MAX_NODES;
    let mut points_left = MAX_POINTS;
    let mut out = Vec::with_capacity(count.min(r.remaining()));
    for _ in 0..count {
        let vector = read_vector(r)?;
        let nodes = vector.nodes.len().saturating_add(vector.clip_nodes.len());
        nodes_left = nodes_left
            .checked_sub(nodes)
            .ok_or_else(|| r.fail("vectors over limit"))?;
        points_left = points_left
            .checked_sub(vector.points.as_chunks::<2>().0.len())
            .ok_or_else(|| r.fail("vectors over limit"))?;
        out.push(vector);
    }
    Ok(out)
}

fn floats(r: &mut Reader<'_>, max: usize) -> Res<Box<[f32]>> {
    let n = r.uint(max)?;
    if n > r.remaining().div_euclid(4) {
        return Err(r.fail("floats past end"));
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(r.f32()?);
    }
    Ok(out.into())
}

fn optional_index(r: &mut Reader<'_>) -> Res<Option<u32>> {
    let raw = r.uint(MAX_INDEX)?;
    Ok(raw
        .checked_sub(1)
        .and_then(|index| u32::try_from(index).ok()))
}

fn small(r: &mut Reader<'_>, max: usize) -> Res<u32> {
    u32::try_from(r.uint(max)?).map_err(|_| r.fail("value over limit"))
}

fn read_vector(r: &mut Reader<'_>) -> Res<Vector> {
    if r.u8()? != 0 {
        return Err(r.fail("unknown vector format"));
    }
    let width = r.f32()?;
    let height = r.f32()?;
    let view_box = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
    let align = r.u8()?;
    let slice = r.u8()? != 0;
    let verb_count = r.uint(MAX_POINTS.saturating_mul(2))?;
    if verb_count > r.remaining() {
        return Err(r.fail("verbs past end"));
    }
    let verbs: Box<[u8]> = r.raw(verb_count)?.into();
    let points = floats(r, MAX_POINTS.saturating_mul(2))?;
    let transforms = floats(
        r,
        MAX_NODES
            .saturating_add(MAX_GRADIENTS)
            .saturating_add(MAX_CLIPS)
            .saturating_mul(6),
    )?;
    let dashes = floats(r, MAX_NODES.saturating_mul(MAX_DASH))?;
    let gradient_count = r.uint(MAX_GRADIENTS)?;
    let mut gradients = Vec::with_capacity(gradient_count.min(r.remaining()));
    for _ in 0..gradient_count {
        gradients.push(read_gradient(r)?);
    }
    let clip_count = r.uint(MAX_CLIPS)?;
    let mut clips = Vec::with_capacity(clip_count.min(r.remaining()));
    for _ in 0..clip_count {
        clips.push(VectorClip {
            user_space: r.u8()? != 0,
            transform: optional_index(r)?,
            start: small(r, MAX_NODES)?,
            end: small(r, MAX_NODES)?,
        });
    }
    let clip_nodes = read_nodes(r)?;
    let nodes = read_nodes(r)?;
    let vector = Vector {
        width,
        height,
        view_box,
        align,
        slice,
        verbs,
        points,
        transforms,
        dashes,
        gradients: gradients.into(),
        clips: clips.into(),
        clip_nodes,
        nodes,
        ..Vector::default()
    };
    validate(&vector).map_or(Ok(vector), |message| Err(r.fail(message)))
}

fn read_gradient(r: &mut Reader<'_>) -> Res<VectorGradient> {
    let flags = r.u8()?;
    let radial = flags & 1 != 0;
    let transform = optional_index(r)?;
    let coord_count = if radial { 6 } else { 4 };
    let mut coords = Vec::with_capacity(coord_count);
    for _ in 0..coord_count {
        coords.push(r.f32()?);
    }
    let stops = r.uint(MAX_STOPS)?;
    let mut offsets = Vec::with_capacity(stops.min(r.remaining()));
    let mut colors = Vec::with_capacity(stops.min(r.remaining()));
    for _ in 0..stops {
        offsets.push(r.f32()?);
        colors.push(r.u32_be()?);
    }
    Ok(VectorGradient {
        radial,
        user_space: flags & 2 != 0,
        spread: flags >> 2,
        transform,
        coords: coords.into(),
        offsets: offsets.into(),
        colors: colors.into(),
    })
}

fn read_paint(r: &mut Reader<'_>) -> Res<VectorPaint> {
    match r.u8()? {
        0 => Ok(VectorPaint::None),
        1 => Ok(VectorPaint::Color(r.u32_be()?)),
        2 => Ok(VectorPaint::Current),
        3 => Ok(VectorPaint::Gradient(small(r, MAX_INDEX)?)),
        _ => Err(r.fail("bad paint")),
    }
}

fn read_nodes(r: &mut Reader<'_>) -> Res<Box<[VectorNode]>> {
    let count = r.uint(MAX_NODES)?;
    let mut out: Vec<VectorNode> = Vec::with_capacity(count.min(r.remaining()));
    for index in 0..count {
        let flags = r.u8()?;
        if flags & !3 != 0 {
            return Err(r.fail("bad vector node"));
        }
        let mut node = VectorNode {
            group: flags & 1 != 0,
            even_odd: flags & 2 != 0,
            transform: optional_index(r)?,
            opacity: r.f32()?,
            clip: optional_index(r)?,
            ..VectorNode::default()
        };
        if node.group {
            let span = small(r, MAX_NODES)?;
            node.end = u32::try_from(index)
                .ok()
                .and_then(|i| i.checked_add(span))
                .ok_or_else(|| r.fail("bad group"))?;
            out.push(node);
            continue;
        }
        node.end = u32::try_from(index.saturating_add(1)).map_err(|_| r.fail("bad shape"))?;
        node.verb_start = small(r, MAX_INDEX)?;
        node.verb_count = small(r, MAX_INDEX)?;
        node.point_start = small(r, MAX_INDEX)?;
        node.fill = read_paint(r)?;
        node.fill_opacity = r.f32()?;
        node.stroke = read_paint(r)?;
        if node.stroke != VectorPaint::None {
            node.stroke_opacity = r.f32()?;
            node.stroke_width = r.f32()?;
            let style = r.u8()?;
            node.cap = style & 0xf;
            node.join = style >> 4;
            node.miter = r.f32()?;
            node.dash_start = small(r, MAX_INDEX)?;
            node.dash_count = small(r, MAX_INDEX)?;
            node.dash_offset = r.f32()?;
        }
        out.push(node);
    }
    Ok(out.into())
}

fn finite(value: f32) -> bool {
    value.is_finite() && value.abs() < COORDINATE_LIMIT
}

fn index_in(index: u32, len: usize) -> bool {
    usize::try_from(index).is_ok_and(|i| i < len)
}

fn validate(v: &Vector) -> Option<&'static str> {
    if !v.view_box.iter().all(|f| finite(*f)) || v.view_box.iter().skip(2).any(|f| *f <= 0.0) {
        return Some("vector: bad viewBox");
    }
    if !(v.width.is_finite() && v.height.is_finite())
        || v.width < 0.0
        || v.height < 0.0
        || v.width > 100_000.0
        || v.height > 100_000.0
    {
        return Some("vector: bad size");
    }
    if v.align > 9 || !v.points.len().is_multiple_of(2) || !v.transforms.len().is_multiple_of(6) {
        return Some("vector: bad layout");
    }
    if !v.points.iter().chain(&*v.transforms).all(|f| finite(*f))
        || !v
            .dashes
            .iter()
            .all(|f| f.is_finite() && *f >= 0.0 && *f < COORDINATE_LIMIT)
        || v.verbs.iter().any(|b| Verb::from_raw(*b).is_none())
    {
        return Some("vector: bad coordinate");
    }
    let transform_count = v.transforms.as_chunks::<6>().0.len();
    for g in &v.gradients {
        let expected = if g.radial { 6 } else { 4 };
        if g.coords.len() != expected
            || !g.coords.iter().all(|f| finite(*f))
            || g.offsets.len() < 2
            || g.spread > 2
            || g.transform.is_some_and(|t| !index_in(t, transform_count))
        {
            return Some("vector: bad gradient");
        }
        let mut last = 0.0_f32;
        for offset in &g.offsets {
            if !offset.is_finite() || *offset < last || *offset > 1.0 {
                return Some("vector: bad gradient offset");
            }
            last = *offset;
        }
    }
    for c in &*v.clips {
        let start = usize::try_from(c.start).unwrap_or(usize::MAX);
        let end = usize::try_from(c.end).unwrap_or(usize::MAX);
        if start > end || end > v.clip_nodes.len() {
            return Some("vector: bad clip");
        }
    }
    check_nodes(v, &v.clip_nodes, false).or_else(|| check_nodes(v, &v.nodes, true))
}

fn check_nodes(v: &Vector, list: &[VectorNode], nested: bool) -> Option<&'static str> {
    let transform_count = v.transforms.as_chunks::<6>().0.len();
    let mut ends: Vec<usize> = Vec::new();
    for (index, node) in list.iter().enumerate() {
        while ends.last().is_some_and(|last| *last <= index) {
            let _ = ends.pop();
        }
        let end = usize::try_from(node.end).unwrap_or(usize::MAX);
        if !(0.0..=1.0).contains(&node.opacity)
            || node
                .transform
                .is_some_and(|t| !index_in(t, transform_count))
        {
            return Some("vector: bad node");
        }
        if node
            .clip
            .is_some_and(|clip| !nested || !index_in(clip, v.clips.len()))
        {
            return Some("vector: bad clip reference");
        }
        if node.group {
            if !nested || end <= index || end > ends.last().copied().unwrap_or(list.len()) {
                return Some("vector: bad group");
            }
            ends.push(end);
            if ends.len() > MAX_DEPTH {
                return Some("vector: drawing nested too deeply");
            }
            continue;
        }
        if let Some(message) = check_shape(v, node) {
            return Some(message);
        }
    }
    None
}

fn check_shape(v: &Vector, node: &VectorNode) -> Option<&'static str> {
    let start = usize::try_from(node.verb_start).unwrap_or(usize::MAX);
    let count = usize::try_from(node.verb_count).unwrap_or(usize::MAX);
    let Some(verbs) = v.verbs.get(start..start.saturating_add(count)) else {
        return Some("vector: bad path range");
    };
    if verbs
        .first()
        .is_some_and(|b| Verb::from_raw(*b) != Some(Verb::Move))
    {
        return Some("vector: path must start with a move");
    }
    let need: usize = verbs
        .iter()
        .filter_map(|b| Verb::from_raw(*b))
        .map(Verb::point_count)
        .sum();
    let point_start = usize::try_from(node.point_start).unwrap_or(usize::MAX);
    if need.saturating_mul(2).saturating_add(point_start) > v.points.len() {
        return Some("vector: path past its points");
    }
    for paint in [node.fill, node.stroke] {
        if let VectorPaint::Gradient(g) = paint
            && !index_in(g, v.gradients.len())
        {
            return Some("vector: bad paint reference");
        }
    }
    let dash_start = usize::try_from(node.dash_start).unwrap_or(usize::MAX);
    let dash_count = usize::try_from(node.dash_count).unwrap_or(usize::MAX);
    let sane = node.fill_opacity.is_finite()
        && node.stroke_opacity.is_finite()
        && node.stroke_width.is_finite()
        && (0.0..1e6).contains(&node.stroke_width)
        && node.miter.is_finite()
        && (1.0..1e4).contains(&node.miter)
        && node.dash_offset.is_finite()
        && node.dash_offset.abs() < COORDINATE_LIMIT;
    if !sane
        || node.cap > 2
        || node.join > 2
        || dash_count > MAX_DASH
        || dash_start.saturating_add(dash_count) > v.dashes.len()
    {
        return Some("vector: bad stroke");
    }
    None
}

