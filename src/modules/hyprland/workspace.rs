// hyprland/workspace — one workspace entry.

#[derive(Clone, Debug)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
    pub occupied: bool,
    pub focused: bool,
}
