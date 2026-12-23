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
uniform sampler2D tex_sharp;
uniform float alpha;
uniform vec4 mask_rect;
uniform vec2 mask_scale;
uniform vec4 corner_radii;
uniform vec4 clip_rect;
uniform float clip_radius;
uniform vec4 raw_bounds;
uniform vec4 uv0_bounds;
uniform vec2 uv0_span;
uniform vec4 uv1_bounds;
uniform vec2 uv1_span;
uniform vec4 glass_optics;   // (bevel_width, refraction, dispersion, corner_exponent)
uniform vec4 glass_frost;    // (frost, edge_frost, bevel_profile, bevel_power)
uniform vec4 glass_color;    // (saturation, brightness, contrast, noise)
uniform vec4 glass_tint;     // (r, g, b, a)
uniform vec4 glass_specular; // (top_sheen, bottom_caustic, rim_width, unused)
uniform vec2 light_dir;
varying vec2 v_coords;

float lp_norm(vec2 v, float p) {
    float m = max(v.x, v.y);
    if (m <= 0.0) {
        return 0.0;
    }
    if (p <= 2.01) {
        return length(v);
    }
    vec2 s = v / m;
    float ax = s.x > 0.0 ? pow(s.x, p) : 0.0;
    float ay = s.y > 0.0 ? pow(s.y, p) : 0.0;
    return m * pow(ax + ay, 1.0 / p);
}

// corner_radii = (top_left, top_right, bottom_right, bottom_left) in raw buffer orientation.
float sd_round_box_4(vec2 rel, vec2 half_size, vec4 radii, float exp_n) {
    vec2 side = rel.x > 0.0 ? vec2(radii.y, radii.z) : vec2(radii.x, radii.w);
    float r = rel.y > 0.0 ? side.y : side.x;
    r = min(r, min(half_size.x, half_size.y));
    vec2 q = abs(rel) - half_size + vec2(r);
    return lp_norm(max(q, vec2(0.0)), exp_n) + min(max(q.x, q.y), 0.0) - r;
}

vec2 sd_grad_4(vec2 rel, vec2 half_size, vec4 radii, float exp_n) {
    float e = 0.5;
    float dx = sd_round_box_4(rel + vec2(e, 0.0), half_size, radii, exp_n)
        - sd_round_box_4(rel - vec2(e, 0.0), half_size, radii, exp_n);
    float dy = sd_round_box_4(rel + vec2(0.0, e), half_size, radii, exp_n)
        - sd_round_box_4(rel - vec2(0.0, e), half_size, radii, exp_n);
    vec2 g = vec2(dx, dy);
    float len = length(g);
    return len > 0.0001 ? (g / len) : vec2(0.0);
}

float clip_coverage(vec2 p) {
    if (clip_rect.z <= 0.0 || clip_rect.w <= 0.0) {
        return 1.0;
    }
    vec2 half_size = clip_rect.zw / mask_scale * 0.5;
    float r = min(clip_radius, min(half_size.x, half_size.y));
    vec2 q = abs((p - clip_rect.xy - clip_rect.zw * 0.5) / mask_scale) - half_size + vec2(r);
    float dist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
    return clamp(0.5 - dist * min(mask_scale.x, mask_scale.y), 0.0, 1.0);
}

vec3 sample_blur(vec2 uv, vec2 disp) {
    if (abs(disp.x) + abs(disp.y) < 0.00001) {
        return texture2D(tex, clamp(uv, uv0_bounds.xy, uv0_bounds.zw)).rgb;
    }
    float r = texture2D(tex, clamp(uv + disp, uv0_bounds.xy, uv0_bounds.zw)).r;
    float g = texture2D(tex, clamp(uv, uv0_bounds.xy, uv0_bounds.zw)).g;
    float b = texture2D(tex, clamp(uv - disp, uv0_bounds.xy, uv0_bounds.zw)).b;
    return vec3(r, g, b);
}

vec3 sample_sharp(vec2 uv, vec2 disp) {
    if (abs(disp.x) + abs(disp.y) < 0.00001) {
        return texture2D(tex_sharp, clamp(uv, uv1_bounds.xy, uv1_bounds.zw)).rgb;
    }
    float r = texture2D(tex_sharp, clamp(uv + disp, uv1_bounds.xy, uv1_bounds.zw)).r;
    float g = texture2D(tex_sharp, clamp(uv, uv1_bounds.xy, uv1_bounds.zw)).g;
    float b = texture2D(tex_sharp, clamp(uv - disp, uv1_bounds.xy, uv1_bounds.zw)).b;
    return vec3(r, g, b);
}

void main() {
    vec2 p = gl_FragCoord.xy;
    vec2 half_size = mask_rect.zw / mask_scale * 0.5;
    vec2 rel = (p - mask_rect.xy - mask_rect.zw * 0.5) / mask_scale;
    float corner_exp = glass_optics.w;
    float dist = sd_round_box_4(rel, half_size, corner_radii, corner_exp);
    float mask = clamp(0.5 - dist * min(mask_scale.x, mask_scale.y), 0.0, 1.0);
    mask *= clip_coverage(p);
    if (mask <= 0.0) {
        gl_FragColor = vec4(0.0);
        return;
    }

    float depth = max(-dist, 0.0);
    float bevel_width = glass_optics.x;
    float refraction = glass_optics.y;
    float dispersion = glass_optics.z;
    float frost = glass_frost.x;
    float edge_frost = glass_frost.y;
    float profile = glass_frost.z;
    float power = glass_frost.w;

    float bend = 0.0;
    if (profile > 1.5) {
        // Dome profile: continuous lensing across the whole interior.
        float max_d = max(min(half_size.x, half_size.y), 1.0);
        float u = clamp(1.0 - depth / max_d, 0.0, 1.0);
        bend = u > 0.0 ? pow(u, power) : 0.0;
    } else if (bevel_width > 0.001 && depth < bevel_width) {
        float t = clamp(depth / bevel_width, 0.0, 1.0);
        float u = 1.0 - t;
        if (profile > 0.5) {
            // Spherical meniscus: zero slope at inner bevel, steep curvature at outer rim.
            float s = clamp(1.0 - sqrt(max(1.0 - u * u, 0.0)), 0.0, 1.0);
            bend = s > 0.0 ? pow(s, power) : 0.0;
        } else {
            // C1-smooth Hermite bevel falloff.
            float s = u * u * (3.0 - 2.0 * u);
            bend = s > 0.0 ? pow(s, power) : 0.0;
        }
    }

    vec2 dir = sd_grad_4(rel, half_size, corner_radii, corner_exp);
    vec2 offset_raw = dir * (refraction * bend) * mask_scale;
    vec2 disp_raw = dir * (dispersion * bend) * mask_scale;

    vec2 base_rel = (p - raw_bounds.xy) / max(raw_bounds.zw, vec2(1.0));
    vec2 uv0_per_px = uv0_span / max(raw_bounds.zw, vec2(1.0));
    vec2 uv1_per_px = uv1_span / max(raw_bounds.zw, vec2(1.0));

    vec2 uv0 = base_rel * uv0_span + offset_raw * uv0_per_px;
    vec2 uv1 = base_rel * uv1_span + offset_raw * uv1_per_px;
    vec2 disp0 = disp_raw * uv0_per_px;
    vec2 disp1 = disp_raw * uv1_per_px;

    float edge_t = bevel_width > 0.001 ? smoothstep(0.0, bevel_width, depth) : 1.0;
    float frost_mix = clamp(mix(edge_frost, frost, edge_t), 0.0, 1.0);

    vec3 rgb;
    if (frost_mix <= 0.001) {
        rgb = sample_sharp(uv1, disp1);
    } else if (frost_mix >= 0.999) {
        rgb = sample_blur(uv0, disp0);
    } else {
        vec3 sharp_rgb = sample_sharp(uv1, disp1);
        vec3 blur_rgb = sample_blur(uv0, disp0);
        rgb = mix(sharp_rgb, blur_rgb, frost_mix);
    }

    // Color grading: saturation (vibrancy), contrast, brightness.
    float saturation = glass_color.x;
    float brightness = glass_color.y;
    float contrast = glass_color.z;
    if (abs(saturation - 1.0) > 0.0001) {
        float luma = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
        rgb = mix(vec3(luma), rgb, saturation);
    }
    if (abs(contrast - 1.0) > 0.0001 || abs(brightness) > 0.0001) {
        rgb = (rgb - vec3(0.5)) * contrast + vec3(0.5) + vec3(brightness);
    }
    rgb = clamp(rgb, 0.0, 1.0);

    // Optional backdrop tint in optical pass.
    if (glass_tint.a > 0.0001) {
        rgb = mix(rgb, glass_tint.rgb, glass_tint.a);
    }

    // Directional rim sheen and opposite-edge caustic.
    float top_sheen = glass_specular.x;
    float bottom_caustic = glass_specular.y;
    float rim_width = glass_specular.z;
    if (top_sheen > 0.0001 || bottom_caustic > 0.0001) {
        float facing = dot(dir, light_dir);
        float rim = rim_width > 0.001 ? (1.0 - smoothstep(0.0, rim_width, depth)) : 0.0;
        float caustic_width = max(bevel_width * 0.65, rim_width * 2.0);
        float caustic_env = caustic_width > 0.001
            ? (1.0 - smoothstep(0.0, caustic_width, depth))
            : rim;
        float sheen_f = facing > 0.0 ? pow(facing, 1.5) : 0.0;
        float caustic_f = facing < 0.0 ? facing * facing : 0.0;
        float sheen = top_sheen * rim * sheen_f;
        float caustic = bottom_caustic * caustic_env * caustic_f;
        rgb = clamp(
            rgb + vec3(sheen * 0.55) + (rgb * 0.4 + vec3(0.35)) * (caustic * 0.5),
            0.0,
            1.0
        );
    }

    // Subtle screen-space frosted micro-grain.
    float grain_strength = glass_color.w;
    if (grain_strength > 0.0001) {
        float n = fract(sin(dot(floor(p), vec2(12.9898, 78.233))) * 43758.5453) - 0.5;
        rgb = clamp(rgb + vec3(n * grain_strength), 0.0, 1.0);
    }

    gl_FragColor = vec4(rgb, 1.0) * (alpha * mask);
}
