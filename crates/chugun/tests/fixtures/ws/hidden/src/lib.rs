pub const HIDDEN: u32 = 1;

pub trait Source {
    fn value(&self) -> u32;
}

pub struct Plain;

impl Source for Plain {
    fn value(&self) -> u32 {
        HIDDEN
    }
}

pub fn boxed() -> Box<dyn Source> {
    Box::new(Plain)
}

fn from_registry() -> u32 {
    HIDDEN
}

pub static REGISTRY: &[fn() -> u32] = &[from_registry];
