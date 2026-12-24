use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_VECTOR_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Move,
    Line,
    Quad,
    Cubic,
    Close,
}

impl Verb {
    #[must_use]
    pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Move),
            1 => Some(Self::Line),
            2 => Some(Self::Quad),
            3 => Some(Self::Cubic),
            4 => Some(Self::Close),
            _ => None,
        }
    }

    #[must_use]
    pub const fn point_count(self) -> usize {
        match self {
            Self::Move | Self::Line => 1,
            Self::Quad => 2,
            Self::Cubic => 3,
            Self::Close => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorPaint {
    None,
    Color(u32),
    Current,
    Gradient(u32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct VectorNode {
    pub group: bool,
    pub end: u32,
    pub transform: Option<u32>,
    pub opacity: f32,
    pub clip: Option<u32>,
    pub verb_start: u32,
    pub verb_count: u32,
    pub point_start: u32,
    pub fill: VectorPaint,
    pub fill_opacity: f32,
    pub even_odd: bool,
    pub stroke: VectorPaint,
    pub stroke_opacity: f32,
    pub stroke_width: f32,
    pub cap: u8,
    pub join: u8,
    pub miter: f32,
    pub dash_start: u32,
    pub dash_count: u32,
    pub dash_offset: f32,
}

impl Default for VectorNode {
    fn default() -> Self {
        Self {
            group: false,
            end: 0,
            transform: None,
            opacity: 1.0,
            clip: None,
            verb_start: 0,
            verb_count: 0,
            point_start: 0,
            fill: VectorPaint::Color(0x0000_00ff),
            fill_opacity: 1.0,
            even_odd: false,
            stroke: VectorPaint::None,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            cap: 0,
            join: 0,
            miter: 4.0,
            dash_start: 0,
            dash_count: 0,
            dash_offset: 0.0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VectorGradient {
    pub radial: bool,
    pub user_space: bool,
    pub spread: u8,
    pub transform: Option<u32>,
    pub coords: Box<[f32]>,
    pub offsets: Box<[f32]>,
    pub colors: Box<[u32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VectorClip {
    pub user_space: bool,
    pub transform: Option<u32>,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Vector {
    pub width: f32,
    pub height: f32,
    pub view_box: [f32; 4],
    pub align: u8,
    pub slice: bool,
    pub verbs: Box<[u8]>,
    pub points: Box<[f32]>,
    pub transforms: Box<[f32]>,
    pub dashes: Box<[f32]>,
    pub gradients: Box<[VectorGradient]>,
    pub clips: Box<[VectorClip]>,
    pub clip_nodes: Box<[VectorNode]>,
    pub nodes: Box<[VectorNode]>,
    pub(crate) id: VectorId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VectorId(u64);

impl Default for VectorId {
    fn default() -> Self {
        Self(NEXT_VECTOR_ID.fetch_add(1, Ordering::Relaxed))
    }
}

pub type SharedVector = Rc<Vector>;

impl PartialEq for Vector {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Vector {}

impl Vector {
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id.0
    }

    #[must_use]
    pub fn transform(&self, index: u32) -> Option<[f32; 6]> {
        let start = usize::try_from(index).ok()?.checked_mul(6)?;
        let end = start.checked_add(6)?;
        self.transforms.get(start..end)?.try_into().ok()
    }
}
