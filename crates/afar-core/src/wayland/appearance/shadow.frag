precision highp float;
uniform vec4 fill_color;
uniform vec4 shadow_rect;
uniform float shadow_radius;
uniform float blur_radius;
//_SHAPE_
void main() {
    vec2 p = point();
    float inner = coverage(p, mask_rect, corner_radius);
    if (inner >= 1.0) {
        gl_FragColor = vec4(0.0);
        return;
    }
    float falloff;
    if (blur_radius <= 0.0) {
        falloff = coverage(p, shadow_rect, shadow_radius);
    } else {
        vec2 q = abs((p - shadow_rect.xy - shadow_rect.zw * 0.5) / mask_scale)
            - shadow_rect.zw / mask_scale * 0.5 + vec2(shadow_radius);
        float dist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - shadow_radius;
        if (dist >= blur_radius) {
            falloff = 0.0;
        } else if (dist <= 0.0) {
            falloff = 1.0;
        } else {
            float t = 1.0 - dist / blur_radius;
            falloff = t * t * t;
        }
    }
    float mask = falloff * (1.0 - inner);
    gl_FragColor = fill_color * mask;
}
