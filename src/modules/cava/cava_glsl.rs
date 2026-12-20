// cava/cava_glsl — GLSL fragment source used by the OpenGL frontend.

pub const FRAGMENT_SHADER: &str = r#"
#version 330 core
in vec2 v_uv;
out vec4 out_color;
uniform float values[64];
uniform int bars;
void main() {
    int index = int(v_uv.x * float(bars));
    float level = values[index];
    float visible = step(v_uv.y, level);
    out_color = vec4(vec3(visible), visible);
}
"#;
