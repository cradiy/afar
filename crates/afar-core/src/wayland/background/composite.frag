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
uniform vec2 uv_min;
uniform vec2 uv_max;
varying vec2 v_coords;
//_SHAPE_
void main() {
    vec4 color = texture2D(tex, clamp(v_coords, uv_min, uv_max));
    gl_FragColor = color * alpha * coverage(point(), mask_rect, corner_radius);
}
