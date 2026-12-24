use std::alloc::{GlobalAlloc, Layout, System};

pub struct Passthrough;

unsafe impl GlobalAlloc for Passthrough {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Passthrough = Passthrough;

pub fn touch() -> Vec<u8> {
    vec![1, 2, 3]
}
