use crate::value::{Record, Value};
use crate::vector::SharedVector;

pub const MAX_FORMAT_VERSION: u16 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    VStack,
    HStack,
    ZStack,
    Text,
    Image,
    Spacer,
    Divider,
    Button,
    Toggle,
    TextField,
    Slider,
    Progress,
    Scroll,
    List,
    Grid,
    Conditional,
    ForEach,
    Rect,
    Circle,
    Group,
    Wrap,
    Spinner,
    StepSlider,
    Media,
    Scene3D,
    Particles,
    Segments,
    Fits,
    Bind,
    Svg,
    HScroll,
    RadialProgress,
    InfiniteProgress,
    HList,
    VoiceBlob,
    PieChart,
    SearchField,
    TokenField,
    FireTimer,
    TimePicker,
    Waveform,
    ColorPicker,
    CodeField,
    Chart,
    ChartPreview,
    ChartLegend,
    StoryRing,
}

const KINDS: [NodeKind; 47] = [
    NodeKind::VStack,
    NodeKind::HStack,
    NodeKind::ZStack,
    NodeKind::Text,
    NodeKind::Image,
    NodeKind::Spacer,
    NodeKind::Divider,
    NodeKind::Button,
    NodeKind::Toggle,
    NodeKind::TextField,
    NodeKind::Slider,
    NodeKind::Progress,
    NodeKind::Scroll,
    NodeKind::List,
    NodeKind::Grid,
    NodeKind::Conditional,
    NodeKind::ForEach,
    NodeKind::Rect,
    NodeKind::Circle,
    NodeKind::Group,
    NodeKind::Wrap,
    NodeKind::Spinner,
    NodeKind::StepSlider,
    NodeKind::Media,
    NodeKind::Scene3D,
    NodeKind::Particles,
    NodeKind::Segments,
    NodeKind::Fits,
    NodeKind::Bind,
    NodeKind::Svg,
    NodeKind::HScroll,
    NodeKind::RadialProgress,
    NodeKind::InfiniteProgress,
    NodeKind::HList,
    NodeKind::VoiceBlob,
    NodeKind::PieChart,
    NodeKind::SearchField,
    NodeKind::TokenField,
    NodeKind::FireTimer,
    NodeKind::TimePicker,
    NodeKind::Waveform,
    NodeKind::ColorPicker,
    NodeKind::CodeField,
    NodeKind::Chart,
    NodeKind::ChartPreview,
    NodeKind::ChartLegend,
    NodeKind::StoryRing,
];

impl NodeKind {
    #[must_use]
    pub fn from_raw(raw: u8) -> Option<Self> {
        KINDS.get(usize::from(raw)).copied()
    }

    #[must_use]
    pub const fn is_transparent(self) -> bool {
        matches!(
            self,
            Self::Conditional | Self::ForEach | Self::Group | Self::Bind
        )
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::VStack => "vstack",
            Self::HStack => "hstack",
            Self::ZStack => "zstack",
            Self::Text => "text",
            Self::Image => "image",
            Self::Spacer => "spacer",
            Self::Divider => "divider",
            Self::Button => "button",
            Self::TextField => "textField",
            Self::SearchField => "searchField",
            Self::Scroll => "scroll",
            Self::List => "list",
            Self::Conditional => "conditional",
            Self::ForEach => "forEach",
            Self::Circle => "circle",
            Self::Group => "group",
            Self::Media => "media",
            Self::Spinner => "spinner",
            Self::CodeField => "codeField",
            Self::InfiniteProgress => "infiniteProgress",
            Self::Toggle => "toggle",
            Self::Slider => "slider",
            Self::Progress => "progress",
            Self::Chart
            | Self::ChartLegend
            | Self::ChartPreview
            | Self::ColorPicker
            | Self::FireTimer
            | Self::Fits
            | Self::Grid
            | Self::HList
            | Self::HScroll
            | Self::Particles
            | Self::PieChart
            | Self::RadialProgress
            | Self::Rect
            | Self::Scene3D
            | Self::Segments
            | Self::StepSlider
            | Self::StoryRing
            | Self::Svg
            | Self::TimePicker
            | Self::TokenField
            | Self::VoiceBlob
            | Self::Waveform
            | Self::Wrap
            | Self::Bind => "unsupported",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PropKey(pub u8);

impl PropKey {
    pub const COUNT: u8 = 248;
    pub const TEXT: Self = Self(0);
    pub const SPACING: Self = Self(1);
    pub const ALIGN: Self = Self(2);
    pub const PADDING_H: Self = Self(4);
    pub const PADDING_V: Self = Self(5);
    pub const PADDING_TOP: Self = Self(6);
    pub const PADDING_BOTTOM: Self = Self(7);
    pub const PADDING_LEADING: Self = Self(8);
    pub const PADDING_TRAILING: Self = Self(9);
    pub const WIDTH: Self = Self(10);
    pub const HEIGHT: Self = Self(11);
    pub const MAX_WIDTH: Self = Self(13);
    pub const MAX_HEIGHT: Self = Self(15);
    pub const GROW: Self = Self(16);
    pub const BACKGROUND: Self = Self(17);
    pub const FOREGROUND: Self = Self(18);
    pub const CORNER_RADIUS: Self = Self(19);
    pub const BORDER_COLOR: Self = Self(20);
    pub const BORDER_WIDTH: Self = Self(21);
    pub const OPACITY: Self = Self(22);
    pub const FONT: Self = Self(24);
    pub const FONT_SIZE: Self = Self(25);
    pub const FONT_WEIGHT: Self = Self(26);
    pub const LINE_LIMIT: Self = Self(27);
    pub const TEXT_ALIGN: Self = Self(28);
    pub const IMAGE: Self = Self(29);
    pub const PLACEHOLDER: Self = Self(33);
    pub const COLUMNS: Self = Self(34);
    pub const ON_TAP: Self = Self(35);
    pub const ON_CHANGE: Self = Self(36);
    pub const ON_MENU: Self = Self(61);
    pub const ON_LINK: Self = Self(68);
    pub const ON_LONG_PRESS: Self = Self(117);
    pub const REVEAL: Self = Self(137);
    pub const ON_REVEAL: Self = Self(138);
    pub const CONDITION: Self = Self(38);
    pub const ITEMS: Self = Self(39);
    pub const KEY: Self = Self(40);
    pub const CLIP: Self = Self(42);
    pub const OFFSET_X: Self = Self(44);
    pub const OFFSET_Y: Self = Self(45);
    pub const SCALE: Self = Self(46);
    pub const TINT: Self = Self(50);
    pub const GRADIENT: Self = Self(75);
    pub const MASK: Self = Self(79);
    pub const PADDING: Self = Self(3);
    pub const ROTATION: Self = Self(47);
    pub const PROGRESS: Self = Self(118);
    pub const LINE_WIDTH: Self = Self(119);
    pub const REPLICATE: Self = Self(83);
    pub const COUNTER: Self = Self(131);
    pub const SPANS: Self = Self(125);
    pub const PAGER: Self = Self(192);
    pub const FONT_DESIGN: Self = Self(172);
    pub const BORDER_SIDES: Self = Self(110);
    pub const TWIST: Self = Self(120);
    pub const CUTOUT: Self = Self(141);
    pub const BADGE: Self = Self(142);
    pub const CLOCKWISE: Self = Self(121);
    pub const OFF_TINT: Self = Self(154);
    pub const PEAKS: Self = Self(190);
    pub const PATH_DATA: Self = Self(80);
    pub const BACKDROP: Self = Self(87);
    pub const STROKE: Self = Self(88);
    pub const LINE_CAP: Self = Self(90);
    pub const LINE_JOIN: Self = Self(91);
    pub const FILL_RULE: Self = Self(92);
    pub const MASK_CONTENT: Self = Self(97);
    pub const SVG: Self = Self(112);
    pub const CONTENT_MODE: Self = Self(126);
    pub const SMOOTH_FONTS: Self = Self(145);
    pub const SCALE_X: Self = Self(146);
    pub const SCALE_Y: Self = Self(147);
    pub const Z_INDEX: Self = Self(174);
    pub const ID: Self = Self(48);
    pub const DISABLED: Self = Self(58);
    pub const JUSTIFY: Self = Self(60);
    pub const SECURE: Self = Self(63);
    pub const RICH: Self = Self(156);
    pub const PRESS_SCALE: Self = Self(81);
    pub const PIXEL_CENTER: Self = Self(99);
    pub const CORNERS: Self = Self(109);
    pub const MARGIN_TOP: Self = Self(103);
    pub const MARGIN_BOTTOM: Self = Self(104);
    pub const MARGIN_LEADING: Self = Self(105);
    pub const MARGIN_TRAILING: Self = Self(106);
    pub const ANCHOR: Self = Self(85);
    pub const MIN_WIDTH: Self = Self(12);
    pub const MIN_HEIGHT: Self = Self(14);
    pub const VALUE: Self = Self(30);
    pub const MIN_VALUE: Self = Self(31);
    pub const MAX_VALUE: Self = Self(32);
    pub const BINDING: Self = Self(37);
    pub const HIDDEN: Self = Self(41);
    pub const PRIORITY: Self = Self(57);
    pub const MARGIN: Self = Self(100);
    pub const MARGIN_H: Self = Self(101);
    pub const MARGIN_V: Self = Self(102);
    pub const ALIGN_SELF: Self = Self(111);
    pub const TRUNCATION: Self = Self(139);
    pub const CHECKMARK: Self = Self(140);
    pub const FIRST_LINE_INDENT: Self = Self(216);
    pub const CURSOR: Self = Self(181);
    pub const SECRET_FIELD: Self = Self(241);
    pub const LOAD_MORE: Self = Self(217);
    pub const GEOMETRY_BINDING: Self = Self(229);
}

impl PropKey {
    #[must_use]
    pub const fn is_motion_only(self) -> bool {
        matches!(self.0, 94 | 113 | 143 | 148 | 158 | 199)
    }

    #[must_use]
    pub const fn is_inert(self) -> bool {
        matches!(
            self.0,
            49 | 67 | 69..=71 | 74 | 114 | 122 | 123 | 129 | 130 | 132..=134 | 144 | 150 | 160 | 164 | 168 | 176 | 184..=186 | 201 | 218 | 222 | 223 | 227
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Coalesce,
}

impl BinaryOp {
    #[must_use]
    pub const fn from_raw(raw: u8) -> Option<Self> {
        Some(match raw {
            0 => Self::Add,
            1 => Self::Sub,
            2 => Self::Mul,
            3 => Self::Div,
            4 => Self::Mod,
            5 => Self::Eq,
            6 => Self::Ne,
            7 => Self::Lt,
            8 => Self::Le,
            9 => Self::Gt,
            10 => Self::Ge,
            11 => Self::And,
            12 => Self::Or,
            13 => Self::Coalesce,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Builtin(pub u8);

impl Builtin {
    pub const COUNT: u8 = 75;
    pub const LEN: Self = Self(0);
    pub const SUBSTRING: Self = Self(31);
    pub const FIRST_V7: u8 = 41;
    pub const FIRST_V8: u8 = 62;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Instr {
    Push(Value),
    Slot(usize),
    Local(usize),
    Field(String),
    Index,
    Unary(UnaryOp),
    Binary(BinaryOp),
    Jump(usize),
    JumpIfFalse(usize),
    Call(Builtin, u8),
    Concat(usize),
    MakeList(usize),
    MakeRecord(Box<[String]>),
    Host(usize, u8),
    Apply(usize, u8),
    Each(u8, usize, u8),
    Frame(u8),
    Store(u8),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub code: Box<[Instr]>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ActionOp {
    Set {
        slot: usize,
        expr: usize,
    },
    Append {
        slot: usize,
        expr: usize,
    },
    Remove {
        slot: usize,
        index: usize,
    },
    Toggle {
        slot: usize,
    },
    Emit {
        name: String,
        args: Box<[usize]>,
    },
    SetField {
        slot: usize,
        index: usize,
        field: String,
        expr: usize,
    },
    Animate {
        millis: u32,
        ops: Box<[Self]>,
    },
    IfElse {
        cond: usize,
        then: Box<[Self]>,
        otherwise: Box<[Self]>,
    },
    Host {
        function: usize,
        args: Box<[usize]>,
    },
    Bind {
        expr: usize,
    },
    SetLocal {
        index: usize,
        expr: usize,
    },
    SetIndex {
        slot: usize,
        index: usize,
        expr: usize,
    },
    Timer {
        kind: TimerKind,
        key: Option<usize>,
        delay: usize,
        target: TimerTarget,
        ops: Box<[Self]>,
    },
    CancelTimer {
        expr: usize,
    },
    AwaitHost {
        function: usize,
        args: Box<[usize]>,
        tail: AwaitTail,
    },
    Jump {
        action: usize,
    },
    AwaitGroup {
        race: bool,
        branches: Box<[AwaitBranch]>,
        tail: AwaitTail,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerKind {
    After,
    Every,
    Debounce,
    Throttle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerTarget {
    Discard,
    Bind,
    Local(usize),
    State(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwaitBranch {
    pub function: usize,
    pub args: Box<[usize]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AwaitTail {
    pub timeout: Option<usize>,
    pub result_local: Option<usize>,
    pub resume: Option<usize>,
    pub catch_local: Option<usize>,
    pub on_error: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub ops: Box<[ActionOp]>,
    pub exclusive: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    Constant(Value),
    Expr(usize),
    Binding(usize),
    Action(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prop {
    pub key: PropKey,
    pub value: PropValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub locals: u8,
    pub props: Box<[Prop]>,
    pub children: Box<[usize]>,
}

impl Node {
    #[must_use]
    pub fn prop(&self, key: PropKey) -> Option<&PropValue> {
        self.props.iter().find(|p| p.key == key).map(|p| &p.value)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StateSlot {
    pub name: String,
    pub initial: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handler {
    pub name: String,
    pub parameters: usize,
    pub action: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub slot: usize,
    pub function: usize,
    pub args: Box<[usize]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub version: u16,
    pub title: String,
    pub state: Box<[StateSlot]>,
    pub functions: Box<[String]>,
    pub exprs: Box<[Expr]>,
    pub actions: Box<[Action]>,
    pub nodes: Box<[Node]>,
    pub root: usize,
    pub handlers: Box<[Handler]>,
    pub sources: Box<[Source]>,
    pub meta: Record,
    pub vectors: Box<[SharedVector]>,
}

const _: () = assert!(size_of::<Instr>() <= 32, "Instr must stay within 32 bytes");
const _: () = assert!(size_of::<Node>() <= 40, "Node must stay within 40 bytes");
const _: () = assert!(
    size_of::<ActionOp>() <= 112,
    "ActionOp must stay within 112 bytes"
);
