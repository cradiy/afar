#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
uniform vec2 step;
uniform vec2 uv_min;
uniform vec2 uv_max;
varying vec2 v_coords;
vec4 sample_at(vec2 uv) {
    return texture2D(tex, clamp(uv, uv_min, uv_max));
}
void main() {
    vec4 color = sample_at(v_coords) * 0.2270270270;
    color += (sample_at(v_coords + step) + sample_at(v_coords - step)) * 0.1945945946;
    color += (sample_at(v_coords + step * 2.0) + sample_at(v_coords - step * 2.0)) * 0.1216216216;
    color += (sample_at(v_coords + step * 3.0) + sample_at(v_coords - step * 3.0)) * 0.0540540541;
    color += (sample_at(v_coords + step * 4.0) + sample_at(v_coords - step * 4.0)) * 0.0162162162;
    gl_FragColor = color * alpha;
}
