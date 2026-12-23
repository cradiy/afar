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
    vec4 sum = sample_at(v_coords) * 4.0;
    sum += sample_at(v_coords - halfpixel);
    sum += sample_at(v_coords + halfpixel);
    sum += sample_at(v_coords + vec2(halfpixel.x, -halfpixel.y));
    sum += sample_at(v_coords - vec2(halfpixel.x, -halfpixel.y));
    gl_FragColor = (sum / 8.0) * alpha;
}
