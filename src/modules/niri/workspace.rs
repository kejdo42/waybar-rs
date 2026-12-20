// niri/workspace — workspace description from the niri IPC.

#[derive(Clone, Debug)]
pub struct Workspace {
    pub id: u64,
    pub name: String,
    pub output: String,
    pub active: bool,
}
