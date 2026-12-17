pub struct Command;

impl Command {
    pub fn new() -> Self {
        Self
    }
    pub fn arg(&mut self) -> &mut Self {
        self
    }
    pub fn kill_on_drop(&mut self, _: bool) -> &mut Self {
        self
    }
    pub fn spawn(&mut self) {}
    pub fn status(&mut self) {}
}
