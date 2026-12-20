// hyprland/workspace_identity — stable workspace identity.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceIdentity {
    pub id: i64,
    pub name: String,
}

impl WorkspaceIdentity {
    pub fn new(id: i64, name: &str) -> Self {
        Self {
            id,
            name: name.to_string(),
        }
    }
}
