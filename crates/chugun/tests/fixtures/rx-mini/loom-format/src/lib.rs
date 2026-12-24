#![forbid(unsafe_code)]

mod decode;
mod document;
mod value;
mod vector;

pub use decode::{DecodeError, Limits, decode};
pub use document::{
    Action, ActionOp, AwaitBranch, AwaitTail, BinaryOp, Builtin, Document, Expr, Handler, Instr,
    MAX_FORMAT_VERSION, Node, NodeKind, Prop, PropKey, PropValue, Source, StateSlot, TimerKind,
    TimerTarget, UnaryOp,
};
pub use value::{Record, RowKey, Value, f64_to_i64, i64_to_f64, usize_to_f64};
pub use vector::{SharedVector, Vector, VectorClip, VectorGradient, VectorNode, VectorPaint, Verb};
