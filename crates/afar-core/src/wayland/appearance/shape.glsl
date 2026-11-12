uniform vec4 mask_rect;
uniform vec2 mask_scale;
uniform float corner_radius;
float coverage(vec2 point, vec4 rect, float radius) {
    vec2 q = abs((point - rect.xy - rect.zw * 0.5) / mask_scale)
        - rect.zw / mask_scale * 0.5 + vec2(radius);
    float distance = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    return clamp(0.5 - distance * min(mask_scale.x, mask_scale.y), 0.0, 1.0);
}
vec2 point() {
    return gl_FragCoord.xy;
}
