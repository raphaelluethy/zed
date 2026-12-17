// aux-build:async_process.rs
// aux-build:util.rs
// compile-flags: --test
#![allow(dead_code)]
extern crate async_process;
extern crate util;

use std::fs::{self, File};
use std::io::Read;
use std::process::Command;

// ==================== SHOULD FIRE ====================

fn unbounded(mut file: File) -> std::io::Result<()> {
    Command::new("git").output()?;
    file.read_to_end(&mut Vec::new())?;
    Read::read_to_string(&mut file, &mut String::new())?;
    fs::read("config")?;
    util::command::Child.output()?;
    async_process::Child.output()?;
    Ok(())
}

// ================== SHOULD NOT FIRE ==================

fn bounded(file: File) -> std::io::Result<()> {
    Report.output();
    Report.read_to_end();
    let mut limited = file.take(128);
    limited.read_to_end(&mut Vec::new())?;
    Read::read_to_string(&mut limited, &mut String::new())?;
    Ok(())
}

struct Report;
impl Report {
    fn output(&self) {}
    fn read_to_end(&self) {}
}

#[test]
fn test_read() {
    drop(fs::read("fixture"));
}

#[cfg(test)]
mod tests {
    fn helper() {
        drop(std::fs::read("fixture"));
    }
}
