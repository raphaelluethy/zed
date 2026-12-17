// aux-build:fs.rs
#![crate_name = "dynamic_ui"]
extern crate fs;

// ==================== SHOULD FIRE ====================

pub fn unbounded(files: &dyn fs::Fs) {
    files.load();
    files.load_bytes();
}

// ================== SHOULD NOT FIRE ==================

fn main() {
    use std::sync::atomic::{AtomicBool, Ordering};
    AtomicBool::new(true).load(Ordering::Relaxed);
}
