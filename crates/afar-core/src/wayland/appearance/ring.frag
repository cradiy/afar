precision highp float;
uniform vec4 fill_color;
uniform float border_width;
uniform float alpha;
//_SHAPE_
void main() {
    vec2 edge = vec2(border_width) * mask_scale;
    vec4 outer_rect = vec4(mask_rect.xy - edge, mask_rect.zw + 2.0 * edge);
    float outer_radius = corner_radius > 0.0 ? corner_radius + border_width : 0.0;
    float inner = coverage(point(), mask_rect, corner_radius);
    float outer = coverage(point(), outer_rect, outer_radius);
    float mask = inner >= 1.0 ? 0.0 : clamp((outer - inner) / (1.0 - inner), 0.0, 1.0);
    gl_FragColor = fill_color * alpha * mask;
}
