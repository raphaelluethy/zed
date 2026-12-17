// aux-build:async_process.rs
#![crate_name = "git"]
extern crate async_process;
use async_process::Command;

// ==================== SHOULD FIRE ====================

fn main() -> Result<(), ()> {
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
    fallible_unconfigured()?.spawn();
    async_process::fallible_command()?.spawn();
    fallible_early_unconfigured(condition)?.spawn();
    early_unconfigured(condition).spawn();
    returns_unconfigured(condition).spawn();
    let mut dereferenced = Command::new();
    let command_ref = &mut dereferenced;
    (*command_ref).spawn();
    let mut holder = Holder {
        command: Command::new(),
    };
    holder.command.spawn();
    let mut labeled = 'build: {
        if condition {
            break 'build Command::new();
        }
        configured()
    };
    labeled.spawn();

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
    fallible_configured()?.spawn();
    fallible_configured_with_return(condition)?.spawn();
    fallible_configured_with_try()?.spawn();
    let mut unreachable_branch = if condition {
        configured()
    } else {
        unreachable!()
    };
    unreachable_branch.spawn();
    match condition {
        true => configured(),
        false => panic!(),
    }
    .spawn();
    let mut diverging_return = if condition {
        configured()
    } else {
        return Err(());
    };
    diverging_return.spawn();
    returns_configured(condition).spawn();
    configured_with_nested_closure().spawn();
    (&mut {
        let mut borrowed_block = Command::new();
        borrowed_block.kill_on_drop(true);
        borrowed_block
    })
        .spawn();
    ({
        let mut block_command = Command::new();
        block_command.kill_on_drop(true);
        block_command
    })
    .arg()
    .spawn();
    Ok(())
}

struct GitBinary;
impl GitBinary {
    fn output_bounded(command: &mut Command, _: u64, _: u64) {
        command.spawn();
    }
}

struct Holder {
    command: Command,
}

fn configured() -> Command {
    let mut command = Command::new();
    command.kill_on_drop(true);
    command
}

fn fallible_unconfigured() -> Result<Command, ()> {
    Ok(Command::new())
}

fn fallible_early_unconfigured(flag: bool) -> Result<Command, ()> {
    if flag {
        return Ok(Command::new());
    }
    Ok(configured())
}

fn early_unconfigured(flag: bool) -> Command {
    if flag {
        return Command::new();
    }
    configured()
}

fn returns_unconfigured(flag: bool) -> Command {
    if flag {
        return Command::new();
    }
    return configured();
}

fn fallible_configured() -> Result<Command, ()> {
    Ok(configured())
}

fn fallible_configured_with_return(flag: bool) -> Result<Command, ()> {
    if flag {
        return Err(());
    }
    Ok(configured())
}

fn fallible_configured_with_try() -> Result<Command, ()> {
    let _ = Ok::<(), ()>(())?;
    Ok(configured())
}

fn returns_configured(flag: bool) -> Command {
    if flag {
        return configured();
    }
    return configured();
}

fn configured_with_nested_closure() -> Command {
    let _closure = || {
        return Command::new();
    };
    configured()
}

fn from_caller(mut command: Command) {
    command.spawn();
}
