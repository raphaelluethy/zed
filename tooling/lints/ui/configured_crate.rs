#![crate_name = "pr_ui"]

// ==================== SHOULD FIRE ====================

fn main() -> std::io::Result<()> {
    std::fs::read_to_string("metadata")?;

    // ================== SHOULD NOT FIRE ==================

    std::fs::metadata("metadata")?;
    Ok(())
}
