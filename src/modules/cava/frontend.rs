// cava/frontend — GTK4 drawing frontend selector.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Frontend {
    #[default]
    Raw,
    Glsl,
}
