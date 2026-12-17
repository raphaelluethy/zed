// aux-build:async_process.rs
#![crate_name = "git"]
extern crate async_process;
use async_process::Command;

// ==================== SHOULD FIRE ====================

fn main() {
    Command::new().arg().spawn();
    let mut command = Command::new();
    command.kill_on_drop(true);
    command = Command::new();
    command.spawn();
    let condition = std::env::args().len() > 1;
    let mut conditional = if condition {
        configured()
    } else {
        Command::new()
    };
    conditional.spawn();
    match condition {
        true => Command::new(),
        false => configured(),
    }
    .status();
    GitBinary::output_bounded(&mut Command::new(), 1, 2);

    // ================== SHOULD NOT FIRE ==================

    let mut guarded = if condition {
        configured()
    } else {
        configured()
    };
    guarded.spawn();
    match condition {
        true => configured(),
        false => configured(),
    }
    .spawn();
    command.kill_on_drop(true);
    command.arg().status();
    Command::new().kill_on_drop(false).arg().spawn();
    GitBinary::output_bounded(Command::new().kill_on_drop(false), 1, 2);
    configured().spawn();
    drop(std::process::Command::new("git").status());
}

struct GitBinary;
impl GitBinary {
    fn output_bounded(command: &mut Command, _: u64, _: u64) {
        command.spawn();
    }
}

fn configured() -> Command {
    let mut command = Command::new();
    command.kill_on_drop(true);
    command
}

fn from_caller(mut command: Command) {
    command.spawn();
}
