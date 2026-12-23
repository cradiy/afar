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
uniform vec2 halfpixel;
uniform vec2 uv_min;
uniform vec2 uv_max;
varying vec2 v_coords;
vec4 sample_at(vec2 uv) {
    return texture2D(tex, clamp(uv, uv_min, uv_max));
}
void main() {
    vec4 sum = sample_at(v_coords + vec2(-halfpixel.x * 2.0, 0.0));
    sum += sample_at(v_coords + vec2(-halfpixel.x, halfpixel.y)) * 2.0;
    sum += sample_at(v_coords + vec2(0.0, halfpixel.y * 2.0));
    sum += sample_at(v_coords + vec2(halfpixel.x, halfpixel.y)) * 2.0;
    sum += sample_at(v_coords + vec2(halfpixel.x * 2.0, 0.0));
    sum += sample_at(v_coords + vec2(halfpixel.x, -halfpixel.y)) * 2.0;
    sum += sample_at(v_coords + vec2(0.0, -halfpixel.y * 2.0));
    sum += sample_at(v_coords + vec2(-halfpixel.x, -halfpixel.y)) * 2.0;
    gl_FragColor = (sum / 12.0) * alpha;
}
