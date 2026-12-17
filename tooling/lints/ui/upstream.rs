// ==================== SHOULD FIRE ====================

#[path = "auxiliary/fork_area/child.rs"]
mod child;

// ================== SHOULD NOT FIRE ==================

fn main() -> std::io::Result<()> {
    std::fs::read_to_string("config")?;
    std::process::Command::new("git").output()?;
    Ok(())
}
