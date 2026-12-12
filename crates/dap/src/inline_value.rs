#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineValue {
    Text(String),
    Variable {
        name: String,
        scope: VariableScope,
        case_sensitive: bool,
    },
    Expression(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableScope {
    Local,
    Global,
    Frame,
}

#[derive(Debug, Clone)]
pub struct InlineValueLocation {
    pub value: InlineValue,
    pub row: u32,
    pub column: u32,
}
