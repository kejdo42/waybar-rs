// ext/workspace_manager_binding — binds a workspace name to an output.

#[derive(Clone, Debug)]
pub struct WorkspaceBinding {
    pub name: String,
    pub output: String,
}

impl WorkspaceBinding {
    pub fn new(name: &str, output: &str) -> Self {
        Self {
            name: name.to_string(),
            output: output.to_string(),
        }
    }
}
