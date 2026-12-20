// umbriel/workspace — workspace state.

#[derive(Clone, Debug)]
pub struct Workspace {
    pub name: String,
    pub focused: bool,
    pub occupied: bool,
}
