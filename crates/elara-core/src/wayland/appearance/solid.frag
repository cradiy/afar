precision highp float;
uniform vec4 fill_color;
uniform float alpha;
//_SHAPE_
void main() {
    gl_FragColor = fill_color * alpha * coverage(point(), mask_rect, corner_radius);
}
