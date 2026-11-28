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
uniform vec4 dock_meta;
uniform vec4 dock_flow;
uniform vec4 dock_edges;
uniform vec4 dock_curve;
uniform vec2 uv_span;
uniform vec2 uv_min;
uniform vec2 uv_max;
varying vec2 v_coords;

void main() {
    vec2 b = v_coords / max(uv_span, vec2(0.00001));
    vec2 pos = dst_rect.xy + b * dst_rect.zw;
    float mode = dock_meta.x;
    float horiz = dock_meta.y;
    float flow_pos = dock_meta.z;
    float radius = dock_meta.w;

    float pos_cross = mix(pos.x, pos.y, horiz);
    float pos_flow = mix(pos.y, pos.x, horiz);

    // Mode 4: Vortex (rotated rounded rectangle + subtle interior swirl)
    if (mode > 3.5) {
        vec2 d = vec2(pos_cross - dock_edges.x, pos_flow - dock_edges.y);
        vec2 half_ext = max(dock_edges.zw, vec2(0.5));
        float angle = dock_flow.z;
        float ca = cos(-angle);
        float sa = sin(-angle);
        vec2 p_rot = vec2(ca * d.x - sa * d.y, sa * d.x + ca * d.y);

        float rr = clamp(radius, 0.0, min(half_ext.x, half_ext.y));
        vec2 q = abs(p_rot) - (half_ext - vec2(rr));
        float dist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - rr;
        float edge = clamp(0.5 - dist, 0.0, 1.0);
        if (edge <= 0.0) {
            gl_FragColor = vec4(0.0);
            return;
        }

        float rn = clamp(length(p_rot / half_ext), 0.0, 1.0);
        float inner = dock_flow.w * (1.0 - rn);
        float ci = cos(-inner);
        float si = sin(-inner);
        vec2 p_tex = vec2(ci * p_rot.x - si * p_rot.y, si * p_rot.x + ci * p_rot.y);
        vec2 t_cf = clamp(p_tex / (2.0 * half_ext) + vec2(0.5), 0.0, 1.0);
        vec2 tex_t = mix(vec2(t_cf.x, t_cf.y), vec2(t_cf.y, t_cf.x), horiz);
        vec2 uv = clamp(tex_t * uv_span, uv_min, uv_max);

        vec4 color = texture2D(tex, uv);
#if defined(NO_ALPHA)
        color.a = 1.0;
#endif
        gl_FragColor = color * (alpha * edge);
        return;
    }

    float flow_span = max(dock_flow.y - dock_flow.x, 1.0);
    float v = (pos_flow - dock_flow.x) / flow_span;
    if (v < 0.0 || v > 1.0) {
        gl_FragColor = vec4(0.0);
        return;
    }
    float s = mix(1.0 - v, v, flow_pos);

    float c_lo = dock_edges.x;
    float c_hi = dock_edges.z;
    float s_tex = s;
    float edge = 0.0;
    float shade = 1.0;

    if (mode < 0.5) {
        // Mode 0: Genie & Suck
        float exp_lo = max(dock_curve.x, 0.01);
        float exp_hi = max(dock_curve.y, 0.01);
        float sh_lo = pow(clamp(s, 0.0, 1.0), exp_lo);
        float sh_hi = pow(clamp(s, 0.0, 1.0), exp_hi);
        float sig_lo = sh_lo * sh_lo * (3.0 - 2.0 * sh_lo);
        float sig_hi = sh_hi * sh_hi * (3.0 - 2.0 * sh_hi);
        float raw_lo = mix(dock_edges.x, dock_edges.y, sig_lo);
        float raw_hi = mix(dock_edges.z, dock_edges.w, sig_hi);
        float mid = 4.0 * s * (1.0 - s);
        float waist = max(1.0 - dock_flow.w * mid * mid, 0.05);
        float mid_c = 0.5 * (raw_lo + raw_hi);
        float half_w = max(0.5 * (raw_hi - raw_lo) * waist, 0.5);
        c_lo = mid_c - half_w;
        c_hi = mid_c + half_w;
        float dc = min(pos_cross - c_lo, c_hi - pos_cross);
        float df = min(pos_flow - dock_flow.x, dock_flow.y - pos_flow);
        edge = clamp(min(dc, df) + 0.5, 0.0, 1.0);
        s_tex = pow(clamp(s, 0.0, 1.0), dock_flow.z);
    } else if (mode < 1.5) {
        // Mode 1: Scale (rounded rectangle SDF)
        c_lo = dock_edges.x;
        c_hi = dock_edges.z;
        vec2 box_c = vec2(0.5 * (c_lo + c_hi), 0.5 * (dock_flow.x + dock_flow.y));
        vec2 half_sz = max(vec2(0.5 * (c_hi - c_lo), 0.5 * flow_span), vec2(0.5));
        float rr = clamp(radius, 0.0, min(half_sz.x, half_sz.y));
        vec2 q = abs(vec2(pos_cross, pos_flow) - box_c) - (half_sz - vec2(rr));
        float dist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - rr;
        edge = clamp(0.5 - dist, 0.0, 1.0);
    } else if (mode < 2.5) {
        // Mode 2: Card (3D perspective pitch + 1/z warp + depth shade)
        c_lo = mix(dock_edges.x, dock_edges.y, s);
        c_hi = mix(dock_edges.z, dock_edges.w, s);
        float dc = min(pos_cross - c_lo, c_hi - pos_cross);
        float df = min(pos_flow - dock_flow.x, dock_flow.y - pos_flow);
        edge = clamp(min(dc, df) + 0.5, 0.0, 1.0);
        float k = dock_flow.z;
        s_tex = clamp(s * (1.0 + k) / max(1.0 + k * s, 0.0001), 0.0, 1.0);
        shade = mix(1.0 - dock_curve.x, 1.0, s);
    } else {
        // Mode 3: Fold (4-pleat accordion collapse + crease shading)
        float env_l = mix(dock_edges.x, dock_edges.y, s);
        float env_r = mix(dock_edges.z, dock_edges.w, s);
        float env_c = 0.5 * (env_l + env_r);
        float env_w = max(env_r - env_l, 1.0);
        float pleats = max(dock_flow.z, 1.0);
        float fold_ang = s * 3.14159265 * pleats;
        float w = max(env_w * (1.0 - dock_flow.w * abs(sin(fold_ang))), 1.0);
        c_lo = env_c - 0.5 * w;
        c_hi = env_c + 0.5 * w;
        float dc = min(pos_cross - c_lo, c_hi - pos_cross);
        float df = min(pos_flow - dock_flow.x, dock_flow.y - pos_flow);
        edge = clamp(min(dc, df) + 0.5, 0.0, 1.0);
        s_tex = clamp(
            s + (0.04 * dock_curve.x / pleats) * sin(2.0 * fold_ang),
            0.0,
            1.0
        );
        shade = 1.0 + 0.14 * dock_curve.x * cos(fold_ang);
    }

    if (edge <= 0.0) {
        gl_FragColor = vec4(0.0);
        return;
    }

    float t_cross = clamp((pos_cross - c_lo) / max(c_hi - c_lo, 1.0), 0.0, 1.0);
    float t_flow = mix(1.0 - s_tex, s_tex, flow_pos);
    vec2 tex_t = mix(vec2(t_cross, t_flow), vec2(t_flow, t_cross), horiz);
    vec2 uv = clamp(tex_t * uv_span, uv_min, uv_max);

    vec4 color = texture2D(tex, uv);
#if defined(NO_ALPHA)
    color.a = 1.0;
#endif
    color.rgb = min(color.rgb * shade, vec3(color.a));
    gl_FragColor = color * (alpha * edge);
}
