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
uniform vec4 dst_rect;
uniform vec2 genie_y;
uniform vec4 genie_x;
uniform vec3 genie_params;
uniform vec2 uv_span;
uniform vec2 uv_min;
uniform vec2 uv_max;
varying vec2 v_coords;

void main() {
    vec2 b = v_coords / max(uv_span, vec2(0.00001));
    vec2 pos = dst_rect.xy + b * dst_rect.zw;
    float v = (pos.y - genie_y.x) / max(genie_y.y - genie_y.x, 1.0);
    if (v < 0.0 || v > 1.0) {
        gl_FragColor = vec4(0.0);
        return;
    }
    float s = mix(1.0 - v, v, genie_params.z);
    float s_sh = pow(clamp(s, 0.0, 1.0), 0.85);
    float sigma = s_sh * s_sh * (3.0 - 2.0 * s_sh);
    float cx = mix(genie_x.x, genie_x.y, sigma);
    float w_base = mix(genie_x.z, genie_x.w, sigma);
    float mid = 4.0 * s * (1.0 - s);
    float w = max(w_base * (1.0 - genie_params.x * mid * mid), 1.0);
    float x_left = cx - 0.5 * w;
    float x_right = cx + 0.5 * w;

    float dx = min(pos.x - x_left, x_right - pos.x);
    float dy = min(pos.y - genie_y.x, genie_y.y - pos.y);
    float edge = clamp(min(dx, dy) + 0.5, 0.0, 1.0);
    if (edge <= 0.0) {
        gl_FragColor = vec4(0.0);
        return;
    }

    float u_tex = clamp((pos.x - x_left) / w, 0.0, 1.0);
    float s_tex = pow(clamp(s, 0.0, 1.0), genie_params.y);
    float v_tex = mix(1.0 - s_tex, s_tex, genie_params.z);
    vec2 uv = clamp(vec2(u_tex, v_tex) * uv_span, uv_min, uv_max);

    vec4 color = texture2D(tex, uv);
#if defined(NO_ALPHA)
    color.a = 1.0;
#endif
    gl_FragColor = color * (alpha * edge);
}
