use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::element::{
            Kind,
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        },
    },
    utils::{Buffer, Physical, Rectangle, Scale, Size, Transform},
};

use super::{SceneElement, Window, WindowIcon, appearance::AppearanceRenderer};

type DecodedIconMap = HashMap<(PathBuf, u32), Option<(u32, u32, Vec<u8>)>>;

struct DesktopEntry {
    stem: String,
    stem_lower: String,
    wm_class_lower: Option<String>,
    exec_stem_lower: Option<String>,
    icon: String,
}

struct DesktopCatalog {
    entries: Vec<DesktopEntry>,
    icon_roots: Vec<PathBuf>,
    themes: Vec<String>,
    resolved_paths: Mutex<HashMap<String, Option<PathBuf>>>,
    decoded_rgba: Mutex<DecodedIconMap>,
}

static CATALOG: OnceLock<DesktopCatalog> = OnceLock::new();

impl DesktopCatalog {
    fn global() -> &'static Self {
        CATALOG.get_or_init(Self::load)
    }

    fn load() -> Self {
        let data_dirs = xdg_data_dirs();
        let mut entries = Vec::new();
        let mut seen_files = HashSet::new();

        for base in &data_dirs {
            let apps_dir = base.join("applications");
            collect_desktop_files(&apps_dir, 0, &mut seen_files, &mut entries);
        }

        let mut icon_roots = Vec::new();
        if let Some(home) = home_dir() {
            push_existing_dir(&mut icon_roots, home.join(".icons"));
        }
        for base in &data_dirs {
            push_existing_dir(&mut icon_roots, base.join("icons"));
        }
        for extra in [
            "/usr/share/pixmaps",
            "/usr/local/share/pixmaps",
            "/run/current-system/sw/share/pixmaps",
        ] {
            push_existing_dir(&mut icon_roots, PathBuf::from(extra));
        }

        let themes = discover_icon_themes(&icon_roots);

        Self {
            entries,
            icon_roots,
            themes,
            resolved_paths: Mutex::new(HashMap::new()),
            decoded_rgba: Mutex::new(HashMap::new()),
        }
    }

    fn resolve_icon_path(&self, icon_name: Option<&str>, app_id: Option<&str>) -> Option<PathBuf> {
        let lookup_key = format!("{}\u{1f}{}", icon_name.unwrap_or(""), app_id.unwrap_or(""));
        if lookup_key == "\u{1f}" {
            return None;
        }
        if let Some(cached) = self.resolved_paths.lock().unwrap().get(&lookup_key) {
            return cached.clone();
        }

        let mut candidates = Vec::new();
        if let Some(name) = icon_name.map(str::trim).filter(|s| !s.is_empty()) {
            push_unique(&mut candidates, name.to_owned());
        }

        if let Some(raw_id) = app_id.map(str::trim).filter(|s| !s.is_empty()) {
            let id = raw_id.strip_suffix(".desktop").unwrap_or(raw_id);
            let id_lower = id.to_ascii_lowercase();

            // 1. Exact desktop file stem match
            for entry in &self.entries {
                if entry.stem == id {
                    push_unique(&mut candidates, entry.icon.clone());
                }
            }
            // 2. Case-insensitive desktop file stem or StartupWMClass match
            for entry in &self.entries {
                if entry.stem_lower == id_lower
                    || entry.wm_class_lower.as_deref() == Some(id_lower.as_str())
                {
                    push_unique(&mut candidates, entry.icon.clone());
                }
            }
            // 3. Reverse-DNS suffix match (e.g. app_id "firefox" -> "org.mozilla.firefox")
            let dot_suffix = format!(".{id_lower}");
            for entry in &self.entries {
                if entry.stem_lower.ends_with(&dot_suffix)
                    || entry.exec_stem_lower.as_deref() == Some(id_lower.as_str())
                {
                    push_unique(&mut candidates, entry.icon.clone());
                }
            }

            // 4. Direct icon name fallbacks
            push_unique(&mut candidates, id.to_owned());
            if id_lower != id {
                push_unique(&mut candidates, id_lower.clone());
            }
            if let Some((_, tail)) = id_lower.rsplit_once('.')
                && !tail.is_empty()
            {
                push_unique(&mut candidates, tail.to_owned());
            }
        }

        let found = candidates
            .into_iter()
            .find_map(|cand| self.find_icon_file(&cand));
        self.resolved_paths
            .lock()
            .unwrap()
            .insert(lookup_key, found.clone());
        found
    }

    fn find_icon_file(&self, spec: &str) -> Option<PathBuf> {
        let as_path = Path::new(spec);
        if as_path.is_absolute() {
            if is_supported_icon_file(as_path) {
                return Some(as_path.to_path_buf());
            }
            for ext in ["svg", "png"] {
                let with_ext = as_path.with_extension(ext);
                if is_supported_icon_file(&with_ext) {
                    return Some(with_ext);
                }
            }
            return None;
        }

        let stem = spec
            .strip_suffix(".svg")
            .or_else(|| spec.strip_suffix(".png"))
            .or_else(|| spec.strip_suffix(".xpm"))
            .unwrap_or(spec);

        // Search themed directories in priority order: SVG scalable first, then large PNGs.
        for theme in &self.themes {
            for root in &self.icon_roots {
                let theme_dir = root.join(theme);
                if !theme_dir.is_dir() {
                    continue;
                }
                if let Some(svg) = search_theme_svg(&theme_dir, stem) {
                    return Some(svg);
                }
                if let Some(png) = search_theme_png(&theme_dir, stem) {
                    return Some(png);
                }
            }
        }

        // Top-level pixmaps / icon root direct files
        for root in &self.icon_roots {
            for ext in ["svg", "png"] {
                let candidate = root.join(format!("{stem}.{ext}"));
                if is_supported_icon_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn rasterize_file(&self, path: &Path, target_px: u32) -> Option<(u32, u32, Vec<u8>)> {
        let bucket = target_px.clamp(16, 256);
        let key = (path.to_path_buf(), bucket);
        if let Some(cached) = self.decoded_rgba.lock().unwrap().get(&key) {
            return cached.clone();
        }
        let loaded = decode_icon_file(path, bucket);
        self.decoded_rgba
            .lock()
            .unwrap()
            .insert(key, loaded.clone());
        loaded
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn xdg_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        push_existing_dir(&mut dirs, PathBuf::from(data_home));
    } else if let Some(home) = home_dir() {
        push_existing_dir(&mut dirs, home.join(".local/share"));
    }
    if let Some(home) = home_dir() {
        push_existing_dir(&mut dirs, home.join(".local/share/flatpak/exports/share"));
    }
    push_existing_dir(&mut dirs, PathBuf::from("/var/lib/flatpak/exports/share"));

    if let Some(raw) = std::env::var_os("XDG_DATA_DIRS") {
        for part in std::env::split_paths(&raw) {
            push_existing_dir(&mut dirs, part);
        }
    } else {
        push_existing_dir(&mut dirs, PathBuf::from("/usr/local/share"));
        push_existing_dir(&mut dirs, PathBuf::from("/usr/share"));
    }
    push_existing_dir(&mut dirs, PathBuf::from("/run/current-system/sw/share"));
    dirs
}

fn push_existing_dir(list: &mut Vec<PathBuf>, dir: PathBuf) {
    if dir.is_dir() && !list.contains(&dir) {
        list.push(dir);
    }
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.contains(&item) {
        list.push(item);
    }
}

fn collect_desktop_files(
    dir: &Path,
    depth: usize,
    seen_stems: &mut HashSet<String>,
    out: &mut Vec<DesktopEntry>,
) {
    if depth > 2 {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_desktop_files(&path, depth + 1, seen_stems, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !seen_stems.insert(stem.to_owned()) {
            continue;
        }
        if let Some(parsed) = parse_desktop_file(&path, stem) {
            out.push(parsed);
        }
    }
}

fn parse_desktop_file(path: &Path, stem: &str) -> Option<DesktopEntry> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut icon = None;
    let mut wm_class = None;
    let mut exec_stem = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_entry = true;
                continue;
            }
            if in_entry {
                break;
            }
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Icon" if !val.is_empty() => icon = Some(val.to_owned()),
            "StartupWMClass" if !val.is_empty() => wm_class = Some(val.to_ascii_lowercase()),
            "Exec" if !val.is_empty() && exec_stem.is_none() => {
                exec_stem = extract_exec_stem(val);
            }
            _ => {}
        }
    }

    Some(DesktopEntry {
        stem: stem.to_owned(),
        stem_lower: stem.to_ascii_lowercase(),
        wm_class_lower: wm_class,
        exec_stem_lower: exec_stem,
        icon: icon?,
    })
}

fn extract_exec_stem(exec: &str) -> Option<String> {
    for token in exec.split_whitespace() {
        let clean = token.trim_matches('"').trim_matches('\'');
        if clean.is_empty() || clean == "env" || clean.contains('=') {
            continue;
        }
        let name = Path::new(clean).file_name()?.to_str()?;
        if !name.is_empty() {
            return Some(name.to_ascii_lowercase());
        }
    }
    None
}

fn discover_icon_themes(icon_roots: &[PathBuf]) -> Vec<String> {
    let mut initial = Vec::new();
    if let Ok(env_theme) = std::env::var("ICON_THEME") {
        push_unique(&mut initial, env_theme.trim().to_owned());
    }
    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")));
    if let Some(cfg) = config_root {
        for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
            if let Ok(text) = fs::read_to_string(cfg.join(rel)) {
                for line in text.lines() {
                    if let Some((k, v)) = line.split_once('=')
                        && k.trim() == "gtk-icon-theme-name"
                    {
                        let cleaned = v.trim().trim_matches('"').trim_matches('\'');
                        push_unique(&mut initial, cleaned.to_owned());
                    }
                }
            }
        }
        if let Ok(text) = fs::read_to_string(cfg.join("kdeglobals")) {
            let mut in_icons = false;
            for line in text.lines() {
                let t = line.trim();
                if t.starts_with('[') && t.ends_with(']') {
                    in_icons = t == "[Icons]";
                    continue;
                }
                if in_icons
                    && let Some((k, v)) = t.split_once('=')
                    && k.trim() == "Theme"
                {
                    push_unique(&mut initial, v.trim().to_owned());
                }
            }
        }
    }

    for fallback in [
        "Papirus-Dark",
        "Papirus",
        "breeze-dark",
        "breeze",
        "Adwaita",
        "Yaru",
        "Tela",
        "hicolor",
    ] {
        push_unique(&mut initial, fallback.to_owned());
    }

    // Expand `Inherits=` chains from index.theme
    let mut expanded = Vec::new();
    for theme in initial {
        expand_theme_inherits(&theme, icon_roots, 0, &mut expanded);
    }
    push_unique(&mut expanded, "hicolor".to_owned());
    expanded
}

fn expand_theme_inherits(theme: &str, icon_roots: &[PathBuf], depth: usize, out: &mut Vec<String>) {
    if depth > 5 || theme.is_empty() {
        return;
    }
    let already = out.iter().any(|t| t == theme);
    push_unique(out, theme.to_owned());
    if already {
        return;
    }
    for root in icon_roots {
        let index_path = root.join(theme).join("index.theme");
        let Ok(content) = fs::read_to_string(index_path) else {
            continue;
        };
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=')
                && k.trim() == "Inherits"
            {
                for parent in v.split(',') {
                    expand_theme_inherits(parent.trim(), icon_roots, depth + 1, out);
                }
                return;
            }
        }
    }
}

fn is_supported_icon_file(path: &Path) -> bool {
    path.is_file()
        && matches!(
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("svg" | "png")
        )
}

fn search_theme_svg(theme_dir: &Path, stem: &str) -> Option<PathBuf> {
    let filename = format!("{stem}.svg");
    [
        theme_dir.join("scalable/apps").join(&filename),
        theme_dir.join("apps/scalable").join(&filename),
        theme_dir.join("scalable/places").join(&filename),
        theme_dir.join("scalable/categories").join(&filename),
        theme_dir.join("scalable/devices").join(&filename),
        theme_dir.join("scalable/mimetypes").join(&filename),
        theme_dir.join("apps/64").join(&filename),
        theme_dir.join("apps/48").join(&filename),
        theme_dir.join("64x64/apps").join(&filename),
        theme_dir.join("48x48/apps").join(&filename),
    ]
    .into_iter()
    .find(|direct| direct.is_file())
}

fn search_theme_png(theme_dir: &Path, stem: &str) -> Option<PathBuf> {
    let filename = format!("{stem}.png");
    for size in [
        "256x256@2",
        "256x256",
        "128x128@2",
        "128x128",
        "96x96",
        "64x64@2",
        "64x64",
        "48x48@2",
        "48x48",
        "512x512",
        "32x32",
    ] {
        for sub in ["apps", "places", "categories", "devices", "status"] {
            let p1 = theme_dir.join(size).join(sub).join(&filename);
            if p1.is_file() {
                return Some(p1);
            }
        }
    }
    for num in ["256", "128", "96", "64", "48", "32"] {
        let p2 = theme_dir.join("apps").join(num).join(&filename);
        if p2.is_file() {
            return Some(p2);
        }
    }
    None
}

fn decode_icon_file(path: &Path, target_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let data = fs::read(path).ok()?;
    if data.len() > 8 * 1024 * 1024 {
        return None;
    }
    match ext.as_str() {
        "svg" => rasterize_svg_bytes(&data, target_px),
        "png" => decode_png_bytes(&data, target_px),
        _ => None,
    }
}

fn rasterize_svg_bytes(data: &[u8], target_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(data, &opt).ok()?;
    let svg_size = tree.size();
    if svg_size.width() <= 0.0 || svg_size.height() <= 0.0 {
        return None;
    }
    let out = target_px.max(16);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(out, out)?;
    let scale = (out as f32 / svg_size.width()).min(out as f32 / svg_size.height());
    let tx = (out as f32 - svg_size.width() * scale) * 0.5;
    let ty = (out as f32 - svg_size.height() * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // `tiny_skia::Pixmap` stores premultiplied [R, G, B, A]; convert to native Argb8888.
    let src = pixmap.data();
    let mut argb = Vec::with_capacity(src.len());
    for px in src.as_chunks::<4>().0 {
        let word = (u32::from(px[3]) << 24)
            | (u32::from(px[0]) << 16)
            | (u32::from(px[1]) << 8)
            | u32::from(px[2]);
        argb.extend_from_slice(&word.to_ne_bytes());
    }
    Some((out, out, argb))
}

fn decode_png_bytes(data: &[u8], target_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let buf_size = reader.output_buffer_size()?;
    if buf_size > 16 * 1024 * 1024 {
        return None;
    }
    let mut raw = vec![0_u8; buf_size];
    let info = reader.next_frame(&mut raw).ok()?;
    let w = info.width;
    let h = info.height;
    if w == 0 || h == 0 {
        return None;
    }
    let slice = &raw[..info.buffer_size()];

    // Convert decoded PNG frame to premultiplied [R, G, B, A]
    let mut premul = Vec::with_capacity((w * h * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => {
            for px in slice.as_chunks::<4>().0 {
                let a = u16::from(px[3]);
                premul.push(((u16::from(px[0]) * a + 127) / 255) as u8);
                premul.push(((u16::from(px[1]) * a + 127) / 255) as u8);
                premul.push(((u16::from(px[2]) * a + 127) / 255) as u8);
                premul.push(px[3]);
            }
        }
        png::ColorType::Rgb => {
            for px in slice.as_chunks::<3>().0 {
                premul.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in slice.as_chunks::<2>().0 {
                let a = u16::from(px[1]);
                let v = ((u16::from(px[0]) * a + 127) / 255) as u8;
                premul.extend_from_slice(&[v, v, v, px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in slice {
                premul.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return None,
    }

    let out = target_px.max(16);
    let argb = resample_premul_rgba_to_argb(&premul, w, h, out);
    Some((out, out, argb))
}

/// Resamples premultiplied RGBA pixels `(src_w, src_h)` aspect-fitted into an `out × out`
/// native `Argb8888` buffer using area-averaging when downscaling and bilinear filtering
/// when upscaling.
pub(super) fn resample_premul_rgba_to_argb(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    out: u32,
) -> Vec<u8> {
    let scale = (out as f64 / src_w as f64).min(out as f64 / src_h as f64);
    let fit_w = ((src_w as f64 * scale).round() as u32).clamp(1, out);
    let fit_h = ((src_h as f64 * scale).round() as u32).clamp(1, out);
    let off_x = (out - fit_w) / 2;
    let off_y = (out - fit_h) / 2;

    let mut dst = vec![0_u8; (out * out * 4) as usize];
    for dy in 0..fit_h {
        for dx in 0..fit_w {
            let rgba: [u8; 4] = if fit_w < src_w || fit_h < src_h {
                // Area box filter for crisp downscaling without aliasing
                let x0 = (dx as f64 * src_w as f64 / fit_w as f64).floor() as u32;
                let x1 = (((dx + 1) as f64 * src_w as f64 / fit_w as f64).ceil() as u32)
                    .clamp(x0 + 1, src_w);
                let y0 = (dy as f64 * src_h as f64 / fit_h as f64).floor() as u32;
                let y1 = (((dy + 1) as f64 * src_h as f64 / fit_h as f64).ceil() as u32)
                    .clamp(y0 + 1, src_h);
                let mut sum = [0_u64; 4];
                let count = u64::from((x1 - x0) * (y1 - y0));
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let idx = ((sy * src_w + sx) * 4) as usize;
                        for c in 0..4 {
                            sum[c] += u64::from(src[idx + c]);
                        }
                    }
                }
                std::array::from_fn(|c| ((sum[c] + count / 2) / count) as u8)
            } else {
                // Bilinear interpolation for smooth upscaling
                let gx = ((dx as f64 + 0.5) * src_w as f64 / fit_w as f64 - 0.5)
                    .clamp(0.0, (src_w - 1) as f64);
                let gy = ((dy as f64 + 0.5) * src_h as f64 / fit_h as f64 - 0.5)
                    .clamp(0.0, (src_h - 1) as f64);
                let x0 = gx.floor() as u32;
                let y0 = gy.floor() as u32;
                let x1 = (x0 + 1).min(src_w - 1);
                let y1 = (y0 + 1).min(src_h - 1);
                let fx = gx - x0 as f64;
                let fy = gy - y0 as f64;
                let sample = |x: u32, y: u32, c: usize| -> f64 {
                    f64::from(src[((y * src_w + x) * 4) as usize + c])
                };
                std::array::from_fn(|c| {
                    let top = sample(x0, y0, c) * (1.0 - fx) + sample(x1, y0, c) * fx;
                    let bot = sample(x0, y1, c) * (1.0 - fx) + sample(x1, y1, c) * fx;
                    (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8
                })
            };

            let word = (u32::from(rgba[3]) << 24)
                | (u32::from(rgba[0]) << 16)
                | (u32::from(rgba[1]) << 8)
                | u32::from(rgba[2]);
            let out_idx = (((off_y + dy) * out + (off_x + dx)) * 4) as usize;
            dst[out_idx..out_idx + 4].copy_from_slice(&word.to_ne_bytes());
        }
    }
    dst
}

#[derive(Clone, PartialEq, Eq)]
enum ResolvedIconKey {
    ProtocolBuffer { id: u64, phys_px: i32 },
    ThemeFile { path: PathBuf, phys_px: i32 },
}

pub(super) fn resolve_window_icon_argb(window: &Window, phys_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let phys_px = phys_px.clamp(16, 256);
    if let Some(icon) = window.icon()
        && let Some(image) = icon.images().iter().min_by_key(|img| {
            let effective = (img.size() * img.scale()) as i32;
            let target = phys_px as i32;
            if effective >= target {
                effective - target
            } else {
                (target - effective) * 2 + 64
            }
        })
    {
        let (w, h) = (image.width(), image.height());
        let mut premul_rgba = Vec::with_capacity((w * h * 4) as usize);
        for &argb in image.pixels() {
            premul_rgba.push(((argb >> 16) & 0xff) as u8);
            premul_rgba.push(((argb >> 8) & 0xff) as u8);
            premul_rgba.push((argb & 0xff) as u8);
            premul_rgba.push(((argb >> 24) & 0xff) as u8);
        }
        let resampled = resample_premul_rgba_to_argb(&premul_rgba, w, h, phys_px);
        return Some((phys_px, phys_px, resampled));
    }
    let catalog = DesktopCatalog::global();
    let explicit_name = window.icon().and_then(|arc| arc.name().map(str::to_owned));
    let app_id = window.app_id();
    let path = catalog.resolve_icon_path(explicit_name.as_deref(), app_id.as_deref())?;
    catalog.rasterize_file(&path, phys_px)
}

pub(super) fn resolve_custom_icon_argb(
    spec: &str,
    phys_px: u32,
    tint_rgba: Option<[u8; 4]>,
) -> Option<(u32, u32, Vec<u8>)> {
    let phys_px = phys_px.clamp(12, 256);
    let catalog = DesktopCatalog::global();
    let path = catalog.find_icon_file(spec)?;
    let (w, h, mut bytes) = catalog.rasterize_file(&path, phys_px)?;
    let is_symbolic = path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem.ends_with("-symbolic"));
    if is_symbolic && let Some([tr, tg, tb, ta]) = tint_rgba {
        for chunk in bytes.as_chunks_mut::<4>().0 {
            let word = u32::from_ne_bytes(*chunk);
            let src_a = (word >> 24) & 0xff;
            if src_a == 0 {
                continue;
            }
            let a = ((src_a * u32::from(ta) + 127) / 255).min(255);
            let r = (u32::from(tr) * a + 127) / 255;
            let g = (u32::from(tg) * a + 127) / 255;
            let b = (u32::from(tb) * a + 127) / 255;
            let out = (a << 24) | (r << 16) | (g << 8) | b;
            chunk.copy_from_slice(&out.to_ne_bytes());
        }
    }
    Some((w, h, bytes))
}

#[derive(Default)]
pub(super) struct AppIconSlot {
    cached: Option<(ResolvedIconKey, MemoryRenderBuffer, Size<i32, Buffer>)>,
}

impl AppIconSlot {
    pub fn render<R: AppearanceRenderer>(
        &mut self,
        renderer: &mut R,
        window: &Window,
        phys_rect: Rectangle<f64, Physical>,
        logical_size: i32,
        scale: Scale<f64>,
        opacity: f32,
    ) -> Result<Option<SceneElement<R>>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let protocol_icon = window.icon().map(|arc| arc.as_ref());
        let app_id = window.app_id();
        let density = scale.x.max(scale.y).clamp(0.5, 4.0);
        let phys_px = ((f64::from(logical_size.max(12)) * density).round() as i32).clamp(16, 256);

        // 1. Prefer explicit `xdg-toplevel-icon-v1` or X11 `_NET_WM_ICON` pixel buffers when provided by the client.
        if let Some(icon) = protocol_icon
            && let Some(image) = icon.images().iter().min_by_key(|img| {
                let effective = (img.size() * img.scale()) as i32;
                if effective >= phys_px {
                    effective - phys_px
                } else {
                    (phys_px - effective) * 2 + 64
                }
            })
        {
            let key = ResolvedIconKey::ProtocolBuffer {
                id: icon.id(),
                phys_px,
            };
            if self.cached.as_ref().is_none_or(|(prev, _, _)| prev != &key) {
                let (w, h) = (image.width(), image.height());
                let mut premul_rgba = Vec::with_capacity((w * h * 4) as usize);
                for &argb in image.pixels() {
                    premul_rgba.push(((argb >> 16) & 0xff) as u8);
                    premul_rgba.push(((argb >> 8) & 0xff) as u8);
                    premul_rgba.push((argb & 0xff) as u8);
                    premul_rgba.push(((argb >> 24) & 0xff) as u8);
                }
                let resampled =
                    resample_premul_rgba_to_argb(&premul_rgba, w, h, phys_px as u32);
                let buf = MemoryRenderBuffer::from_slice(
                    &resampled,
                    Fourcc::Argb8888,
                    (phys_px, phys_px),
                    1,
                    Transform::Normal,
                    None,
                );
                self.cached = Some((key, buf, (phys_px, phys_px).into()));
            }
            let (_, buffer, phys_size) = self.cached.as_ref().unwrap();
            return Ok(Some(SceneElement::Decoration(
                MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_rect.loc,
                    buffer,
                    Some(opacity),
                    Some(Rectangle::from_size(
                        (f64::from(phys_size.w), f64::from(phys_size.h)).into(),
                    )),
                    Some((logical_size, logical_size).into()),
                    Kind::Unspecified,
                )?,
            )));
        }

        // 2. Resolve `xdg-toplevel-icon-v1` icon_name or `app_id` through `.desktop` & XDG icon themes.
        let explicit_name = protocol_icon.and_then(WindowIcon::name);
        let catalog = DesktopCatalog::global();
        let Some(path) = catalog.resolve_icon_path(explicit_name, app_id.as_deref()) else {
            self.cached = None;
            return Ok(None);
        };
        let key = ResolvedIconKey::ThemeFile {
            path: path.clone(),
            phys_px,
        };
        if self.cached.as_ref().is_none_or(|(prev, _, _)| prev != &key) {
            let Some((w, h, bytes)) = catalog.rasterize_file(&path, phys_px as u32) else {
                self.cached = None;
                return Ok(None);
            };
            let buf = MemoryRenderBuffer::from_slice(
                &bytes,
                Fourcc::Argb8888,
                (w as i32, h as i32),
                1,
                Transform::Normal,
                None,
            );
            self.cached = Some((key, buf, (w as i32, h as i32).into()));
        }
        let (_, buffer, phys_size) = self.cached.as_ref().unwrap();
        Ok(Some(SceneElement::Decoration(
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                phys_rect.loc,
                buffer,
                Some(opacity),
                Some(Rectangle::from_size(
                    (f64::from(phys_size.w), f64::from(phys_size.h)).into(),
                )),
                Some((logical_size, logical_size).into()),
                Kind::Unspecified,
            )?,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_and_png_decoders_produce_non_empty_premultiplied_argb_icons() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
            <rect x="6" y="6" width="52" height="52" rx="14" fill="#6366f1"/>
            <circle cx="32" cy="32" r="14" fill="#ffffff"/>
        </svg>"##;
        let (w, h, bytes) = rasterize_svg_bytes(svg, 48).expect("SVG icon rasterizes");
        assert_eq!((w, h), (48, 48));
        assert_eq!(bytes.len(), 48 * 48 * 4);
        let center_idx = ((24 * 48 + 24) * 4) as usize;
        let center_px = u32::from_ne_bytes(bytes[center_idx..center_idx + 4].try_into().unwrap());
        assert_eq!(center_px >> 24, 255);
        assert_eq!(center_px & 0x00ff_ffff, 0x00ff_ffff);

        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 4, 4);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            let mut data = [0_u8; 4 * 4 * 4];
            for px in data.as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[32, 192, 128, 255]);
            }
            writer.write_image_data(&data).unwrap();
        }
        let (pw, ph, decoded) = decode_png_bytes(&png_bytes, 32).expect("PNG icon decodes");
        assert_eq!((pw, ph), (32, 32));
        let sample = u32::from_ne_bytes(decoded[0..4].try_into().unwrap());
        assert_eq!(sample, (255 << 24) | (32 << 16) | (192 << 8) | 128);
    }
}
