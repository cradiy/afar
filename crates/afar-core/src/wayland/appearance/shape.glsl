uniform vec4 mask_rect;
uniform vec2 mask_scale;
uniform float corner_radius;
float sd_round_box(vec2 point, vec4 rect, float radius) {
    vec2 half_size = rect.zw / mask_scale * 0.5;
    float r = min(radius, min(half_size.x, half_size.y));
    vec2 q = abs((point - rect.xy - rect.zw * 0.5) / mask_scale) - half_size + vec2(r);
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}
vec2 round_box_dir(vec2 point, vec4 rect, float radius) {
    vec2 half_size = rect.zw / mask_scale * 0.5;
    float r = min(radius, min(half_size.x, half_size.y));
    vec2 rel = (point - rect.xy - rect.zw * 0.5) / mask_scale;
    vec2 s = vec2(rel.x < 0.0 ? -1.0 : 1.0, rel.y < 0.0 ? -1.0 : 1.0);
    vec2 q = abs(rel) - half_size + vec2(r);
    vec2 g;
    if (q.x > 0.0 && q.y > 0.0) {
        float len = length(q);
        g = len > 0.0001 ? (q / len) : vec2(0.70710678, 0.70710678);
    } else if (q.x > q.y) {
        g = vec2(1.0, 0.0);
    } else {
        g = vec2(0.0, 1.0);
    }
    return g * s;
}
float coverage(vec2 point, vec4 rect, float radius) {
    float distance = sd_round_box(point, rect, radius);
    return clamp(0.5 - distance * min(mask_scale.x, mask_scale.y), 0.0, 1.0);
}
vec2 point() {
    return gl_FragCoord.xy;
}
