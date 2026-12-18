use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, OnceLock, RwLock},
};

use ab_glyph::{Font, FontVec, GlyphId, PxScale, ScaleFont};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::element::{
            Kind,
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        },
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};

use super::{SceneElement, appearance::AppearanceRenderer};

const MAX_DYNAMIC_FONTS: usize = 32;
const MAX_FC_FAILED_QUERIES: usize = 64;

enum LazyFontSource {
    File(PathBuf),
    Memory(Vec<u8>),
}

struct LazyFace {
    source: LazyFontSource,
    index: u32,
}

impl LazyFace {
    fn from_face(db: &fontdb::Database, id: fontdb::ID) -> Option<Self> {
        let face = db.face(id)?;
        let index = face.index;
        let source = match &face.source {
            fontdb::Source::File(path) => LazyFontSource::File(path.clone()),
            fontdb::Source::Binary(data) => LazyFontSource::Memory((**data).as_ref().to_vec()),
        };
        Some(Self { source, index })
    }

    fn load(&self) -> Option<Arc<FontVec>> {
        let font = match &self.source {
            LazyFontSource::File(path) => {
                let bytes = fs::read(path).ok()?;
                FontVec::try_from_vec_and_index(bytes, self.index).ok()?
            }
            LazyFontSource::Memory(bytes) => {
                FontVec::try_from_vec_and_index(bytes.clone(), self.index).ok()?
            }
        };
        Some(Arc::new(font))
    }
}

#[derive(Clone)]
struct ResolvedGlyph {
    font_index: usize,
    font: Arc<FontVec>,
    glyph: GlyphId,
}

struct FontStore {
    loaded: Vec<Arc<FontVec>>,
    loaded_keys: HashSet<(PathBuf, u32)>,
    // Fallback pool used only when Fontconfig (`fc-match`) is unavailable.
    lazy_fallback: Vec<LazyFace>,
    lazy_cursor: usize,
    fc_available: bool,
    fc_failed_queries: usize,
}

struct FontSystem {
    store: RwLock<FontStore>,
    ascii_cache: [OnceLock<Option<ResolvedGlyph>>; 128],
    glyph_cache: RwLock<HashMap<char, Option<ResolvedGlyph>>>,
}

static FONTS: OnceLock<FontSystem> = OnceLock::new();

fn parse_fc_match_output(stdout: &str) -> Option<(PathBuf, u32)> {
    let line = stdout.lines().next()?.trim_end_matches(['\r', '\n']);
    let (file, raw_index) = line.rsplit_once('\t')?;
    if file.is_empty() {
        return None;
    }
    // Fontconfig stores FreeType named variable-font instance IDs in the upper
    // 16 bits of `index`; the lower 16 bits hold the TTC/OTF face index.
    let index = raw_index.trim().parse::<u32>().ok()? & 0xFFFF;
    Some((PathBuf::from(file), index))
}

/// Queries Linux Fontconfig (`fc-match`) for an outline font face matching `pattern`.
/// Uses the system's pre-built Fontconfig binary cache and user/distro configuration
/// rather than hardcoding font family names, filenames, or search paths.
fn fc_match_face(pattern: &str) -> Option<(PathBuf, u32)> {
    let output = Command::new("fc-match")
        .args(["-f", "%{file}\t%{index}\n", pattern])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = std::str::from_utf8(&output.stdout).ok()?;
    parse_fc_match_output(stdout)
}

fn load_font_file(path: &PathBuf, index: u32) -> Option<Arc<FontVec>> {
    let bytes = fs::read(path).ok()?;
    FontVec::try_from_vec_and_index(bytes, index)
        .ok()
        .map(Arc::new)
}

fn load_generic_fontdb_fallback() -> FontStore {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();

    let mut selected = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_paths = HashSet::new();

    for weight in [fontdb::Weight::MEDIUM, fontdb::Weight::NORMAL] {
        let query = fontdb::Query {
            families: &[fontdb::Family::SansSerif],
            weight,
            stretch: fontdb::Stretch::Normal,
            style: fontdb::Style::Normal,
        };
        if let Some(id) = db.query(&query)
            && seen_ids.insert(id)
        {
            if let Some(face) = db.face(id)
                && let fontdb::Source::File(path) = &face.source
            {
                seen_paths.insert(path.clone());
            }
            selected.push(id);
            break;
        }
    }

    // Collect remaining normal upright faces ordered by generic weight closeness
    // and file size so static Regular/Medium faces are tried before heavy bundles.
    let mut candidates: Vec<(u8, u64, fontdb::ID)> = db
        .faces()
        .filter(|face| {
            !seen_ids.contains(&face.id)
                && face.style == fontdb::Style::Normal
                && face.stretch == fontdb::Stretch::Normal
        })
        .map(|face| {
            let weight_rank = if face.weight == fontdb::Weight::MEDIUM {
                0
            } else if face.weight == fontdb::Weight::NORMAL {
                1
            } else {
                2
            };
            let file_len = match &face.source {
                fontdb::Source::File(path) => fs::metadata(path).map_or(0, |m| m.len()),
                fontdb::Source::Binary(data) => (**data).as_ref().len() as u64,
            };
            (weight_rank, file_len, face.id)
        })
        .collect();
    candidates.sort_by_key(|&(rank, len, _)| (rank, len));

    for (_, _, id) in candidates {
        if let Some(face) = db.face(id)
            && let fontdb::Source::File(path) = &face.source
            && !seen_paths.insert(path.clone())
        {
            continue;
        }
        if seen_ids.insert(id) {
            selected.push(id);
        }
    }

    let mut lazy_fallback: Vec<LazyFace> = selected
        .into_iter()
        .filter_map(|id| LazyFace::from_face(&db, id))
        .collect();
    let mut loaded = Vec::new();
    let mut lazy_cursor = 0;
    if let Some(first) = lazy_fallback.first() {
        lazy_cursor = 1;
        if let Some(font) = first.load() {
            loaded.push(font);
        }
    }
    // Trim fallback pool to avoid retaining excessive face metadata when unused.
    lazy_fallback.truncate(MAX_DYNAMIC_FONTS * 4);
    FontStore {
        loaded,
        loaded_keys: HashSet::new(),
        lazy_fallback,
        lazy_cursor,
        fc_available: false,
        fc_failed_queries: 0,
    }
}

impl FontSystem {
    fn global() -> &'static Self {
        FONTS.get_or_init(Self::load)
    }

    fn load() -> Self {
        let primary = fc_match_face("sans-serif:weight=medium:slant=roman:outline=true")
            .or_else(|| fc_match_face("sans-serif:slant=roman:outline=true"));
        let store = if let Some((path, index)) = primary
            && let Some(font) = load_font_file(&path, index)
        {
            let mut loaded_keys = HashSet::new();
            loaded_keys.insert((path, index));
            FontStore {
                loaded: vec![font],
                loaded_keys,
                lazy_fallback: Vec::new(),
                lazy_cursor: 0,
                fc_available: true,
                fc_failed_queries: 0,
            }
        } else {
            load_generic_fontdb_fallback()
        };

        Self {
            store: RwLock::new(store),
            ascii_cache: std::array::from_fn(|_| OnceLock::new()),
            glyph_cache: RwLock::new(HashMap::new()),
        }
    }

    fn is_empty(&self) -> bool {
        let store = self.store.read().unwrap();
        store.loaded.is_empty() && store.lazy_cursor >= store.lazy_fallback.len()
    }

    fn find_in_loaded(loaded: &[Arc<FontVec>], ch: char) -> Option<ResolvedGlyph> {
        for (font_index, font) in loaded.iter().enumerate() {
            let glyph = font.glyph_id(ch);
            if glyph.0 != 0 {
                return Some(ResolvedGlyph {
                    font_index,
                    font: Arc::clone(font),
                    glyph,
                });
            }
        }
        None
    }

    fn resolve_uncached(&self, ch: char) -> Option<ResolvedGlyph> {
        // 1. Check already-loaded fonts in memory first.
        let (fc_available, can_query_fc) = {
            let store = self.store.read().unwrap();
            if let Some(found) = Self::find_in_loaded(&store.loaded, ch) {
                return Some(found);
            }
            (
                store.fc_available,
                store.fc_available
                    && !ch.is_control()
                    && store.loaded.len() < MAX_DYNAMIC_FONTS
                    && store.fc_failed_queries < MAX_FC_FAILED_QUERIES,
            )
        };

        // 2. Ask Fontconfig on demand for the system-configured outline font covering `ch`.
        if can_query_fc {
            let pattern = format!(
                "sans-serif:weight=medium:slant=roman:outline=true:charset={:x}",
                ch as u32
            );
            let matched = fc_match_face(&pattern);
            if let Some((path, index)) = matched {
                let already_loaded = self
                    .store
                    .read()
                    .unwrap()
                    .loaded_keys
                    .contains(&(path.clone(), index));
                if !already_loaded
                    && let Some(font) = load_font_file(&path, index)
                {
                    let glyph = font.glyph_id(ch);
                    if glyph.0 != 0 {
                        let mut store = self.store.write().unwrap();
                        if let Some(found) = Self::find_in_loaded(&store.loaded, ch) {
                            return Some(found);
                        }
                        if store.loaded.len() < MAX_DYNAMIC_FONTS
                            && store.loaded_keys.insert((path, index))
                        {
                            let font_index = store.loaded.len();
                            store.loaded.push(Arc::clone(&font));
                            return Some(ResolvedGlyph {
                                font_index,
                                font,
                                glyph,
                            });
                        }
                    }
                }
            }
            let mut store = self.store.write().unwrap();
            store.fc_failed_queries = store.fc_failed_queries.saturating_add(1);
            return None;
        }

        // 3. When Fontconfig is unavailable, probe lazy fontdb fallback faces on demand.
        if !fc_available {
            let mut store = self.store.write().unwrap();
            if let Some(found) = Self::find_in_loaded(&store.loaded, ch) {
                return Some(found);
            }
            while store.lazy_cursor < store.lazy_fallback.len()
                && store.loaded.len() < MAX_DYNAMIC_FONTS
            {
                let cursor = store.lazy_cursor;
                store.lazy_cursor += 1;
                if let Some(font) = store.lazy_fallback[cursor].load() {
                    let glyph = font.glyph_id(ch);
                    if glyph.0 != 0 {
                        let font_index = store.loaded.len();
                        store.loaded.push(Arc::clone(&font));
                        return Some(ResolvedGlyph {
                            font_index,
                            font,
                            glyph,
                        });
                    }
                }
            }
        }
        None
    }

    fn resolve(&self, ch: char) -> Option<ResolvedGlyph> {
        let code = ch as u32;
        if code < 128 {
            return self.ascii_cache[code as usize]
                .get_or_init(|| self.resolve_uncached(ch))
                .clone();
        }
        if let Some(cached) = self.glyph_cache.read().unwrap().get(&ch) {
            return cached.clone();
        }
        let resolved = self.resolve_uncached(ch);
        self.glyph_cache
            .write()
            .unwrap()
            .insert(ch, resolved.clone());
        resolved
    }
}

#[derive(Clone, PartialEq, Eq)]
struct LabelKey {
    text: String,
    max_width: i32,
    height: i32,
    font_tenths: u16,
    scale_milli: u32,
    color: [u8; 4],
    glow: bool,
}

pub(super) struct LabelImage {
    buffer: MemoryRenderBuffer,
    physical: Size<i32, Buffer>,
    logical: Size<i32, Logical>,
}

impl LabelImage {
    pub fn logical_size(&self) -> Size<i32, Logical> {
        self.logical
    }

    pub fn element<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        location: Point<f64, Physical>,
        opacity: f32,
    ) -> Result<SceneElement<R>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        Ok(SceneElement::Decoration(
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                location,
                &self.buffer,
                Some(opacity),
                Some(Rectangle::from_size(
                    (f64::from(self.physical.w), f64::from(self.physical.h)).into(),
                )),
                Some(self.logical),
                Kind::Unspecified,
            )?,
        ))
    }
}

#[derive(Default)]
pub(super) struct LabelCache {
    cached: Option<(LabelKey, LabelImage)>,
}

impl LabelCache {
    pub fn render(
        &mut self,
        text: &str,
        max_width: i32,
        height: i32,
        font_px: f32,
        scale: Scale<f64>,
        color: [u8; 4],
    ) -> Option<&LabelImage> {
        self.render_inner(text, max_width, height, font_px, scale, color, false)
    }

    pub fn render_glow(
        &mut self,
        text: &str,
        max_width: i32,
        height: i32,
        font_px: f32,
        scale: Scale<f64>,
        color: [u8; 4],
    ) -> Option<&LabelImage> {
        self.render_inner(text, max_width, height, font_px, scale, color, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inner(
        &mut self,
        text: &str,
        max_width: i32,
        height: i32,
        font_px: f32,
        scale: Scale<f64>,
        color: [u8; 4],
        glow: bool,
    ) -> Option<&LabelImage> {
        let trimmed = text.trim();
        if trimmed.is_empty() || max_width < 8 || height < 8 {
            self.cached = None;
            return None;
        }
        let density = scale.x.max(scale.y).clamp(0.5, 4.0);
        let font_tenths = (font_px * 10.0).round() as u16;
        let scale_milli = (density * 1000.0).round() as u32;
        let cache_miss = self.cached.as_ref().is_none_or(|(prev, _)| {
            prev.max_width != max_width
                || prev.height != height
                || prev.font_tenths != font_tenths
                || prev.scale_milli != scale_milli
                || prev.color != color
                || prev.glow != glow
                || prev.text != trimmed
        });
        if cache_miss {
            let image = rasterize_label(trimmed, max_width, height, font_px, density, color, glow)?;
            let key = LabelKey {
                text: trimmed.to_owned(),
                max_width,
                height,
                font_tenths,
                scale_milli,
                color,
                glow,
            };
            self.cached = Some((key, image));
        }
        self.cached.as_ref().map(|(_, image)| image)
    }
}

struct PositionedGlyph {
    font: Arc<FontVec>,
    glyph: GlyphId,
    x: f32,
    advance: f32,
}

fn measure_glyphs(system: &FontSystem, text: &str, px: PxScale) -> Vec<PositionedGlyph> {
    let mut out = Vec::with_capacity(text.chars().count());
    let mut cursor = 0.0_f32;
    let mut previous: Option<(usize, GlyphId)> = None;
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        let resolved = system
            .resolve(ch)
            .or_else(|| (ch != ' ').then(|| system.resolve('?')).flatten());
        if let Some(ResolvedGlyph {
            font_index,
            font,
            glyph,
        }) = resolved
        {
            let scaled = font.as_scaled(px);
            if let Some((prev_font, prev_glyph)) = previous
                && prev_font == font_index
            {
                cursor += scaled.kern(prev_glyph, glyph);
            }
            let advance = scaled.h_advance(glyph);
            out.push(PositionedGlyph {
                font,
                glyph,
                x: cursor,
                advance,
            });
            cursor += advance;
            previous = Some((font_index, glyph));
        } else {
            let space = px.x * 0.34;
            cursor += space;
            previous = None;
        }
    }
    out
}

pub(super) fn rasterize_text_argb(
    text: &str,
    max_width: i32,
    height: i32,
    font_px: f32,
    density: f64,
    color: [u8; 4],
) -> Option<(i32, i32, i32, Vec<u8>)> {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_width < 8 || height < 8 {
        return None;
    }
    rasterize_label_raw(trimmed, max_width, height, font_px, density, color, false)
}

fn rasterize_label(
    text: &str,
    max_width: i32,
    height: i32,
    font_px: f32,
    density: f64,
    color: [u8; 4],
    glow: bool,
) -> Option<LabelImage> {
    let (logical_w, phys_w, phys_h, bytes) =
        rasterize_label_raw(text, max_width, height, font_px, density, color, glow)?;
    Some(LabelImage {
        buffer: MemoryRenderBuffer::from_slice(
            &bytes,
            Fourcc::Argb8888,
            (phys_w, phys_h),
            1,
            Transform::Normal,
            None,
        ),
        physical: (phys_w, phys_h).into(),
        logical: (logical_w, height).into(),
    })
}

fn rasterize_label_raw(
    text: &str,
    max_width: i32,
    height: i32,
    font_px: f32,
    density: f64,
    color: [u8; 4],
    glow: bool,
) -> Option<(i32, i32, i32, Vec<u8>)> {
    let system = FontSystem::global();
    if system.is_empty() {
        return rasterize_fallback_ascii_raw(text, max_width, height, density, color);
    }
    let halo_pad_logical = if glow { 6 } else { 0 };
    let text_max_logical = (max_width - halo_pad_logical * 2).max(8);
    let phys_max_w = ((f64::from(text_max_logical) * density).round() as i32).max(8);
    let phys_h = ((f64::from(height) * density).round() as i32).max(8);
    let halo_pad_phys = ((f64::from(halo_pad_logical) * density).round() as i32).max(0);
    let px = PxScale::from((font_px * density as f32).max(8.0));

    let mut glyphs = measure_glyphs(system, text, px);
    if glyphs.is_empty() {
        return rasterize_fallback_ascii_raw(text, max_width, height, density, color);
    }

    let total_width = glyphs.last().map_or(0.0, |g| g.x + g.advance);
    let limit = phys_max_w as f32 - 2.0;
    if total_width > limit {
        let ellipsis_str = if system.resolve('…').is_some() {
            "…"
        } else {
            "..."
        };
        let ellipsis = measure_glyphs(system, ellipsis_str, px);
        let ellipsis_w = ellipsis.last().map_or(0.0, |g| g.x + g.advance);
        let budget = (limit - ellipsis_w).max(0.0);
        let keep = glyphs
            .iter()
            .take_while(|g| g.x + g.advance <= budget)
            .count();
        glyphs.truncate(keep);
        let base_x = glyphs.last().map_or(0.0, |g| g.x + g.advance);
        for mut eg in ellipsis {
            eg.x += base_x;
            glyphs.push(eg);
        }
    }

    let content_w = glyphs
        .last()
        .map_or(0.0, |g| g.x + g.advance)
        .ceil()
        .clamp(4.0, phys_max_w as f32) as i32;
    let logical_w = (((f64::from(content_w) / density).ceil() as i32) + halo_pad_logical * 2)
        .clamp(1, max_width);
    let phys_w = ((f64::from(logical_w) * density).round() as i32).max(4);
    let glyph_origin_x = halo_pad_phys as f32 + 1.0;

    let primary = glyphs[0].font.as_scaled(px);
    let ascent = primary.ascent();
    let descent = primary.descent();
    let baseline = ((phys_h as f32 - (ascent - descent)) * 0.5 + ascent).round();

    let mut alpha_mask = vec![0.0_f32; (phys_w * phys_h) as usize];
    for item in &glyphs {
        let glyph = item
            .glyph
            .with_scale_and_position(px, ab_glyph::point(item.x + glyph_origin_x, baseline));
        if let Some(outlined) = item.font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let x = bounds.min.x as i32 + gx as i32;
                let y = bounds.min.y as i32 + gy as i32;
                if x >= 0 && x < phys_w && y >= 0 && y < phys_h {
                    let slot = &mut alpha_mask[(y * phys_w + x) as usize];
                    *slot = (*slot + coverage).min(1.0);
                }
            });
        }
    }

    let halo = if glow {
        let radius = ((3.5 * density).round() as i32).clamp(2, 10);
        let dy = ((1.2 * density).round() as i32).max(1);
        Some((blur_alpha_mask(&alpha_mask, phys_w, phys_h, radius), dy))
    } else {
        None
    };

    let mut bytes = Vec::with_capacity((phys_w * phys_h * 4) as usize);
    let [cr, cg, cb, ca] = color;
    let base_alpha = f32::from(ca) / 255.0;
    for y in 0..phys_h {
        for x in 0..phys_w {
            let fg_a = (alpha_mask[(y * phys_w + x) as usize] * base_alpha).clamp(0.0, 1.0);
            let shadow_a = if let Some((ref blurred, dy)) = halo {
                let sy = (y - dy).clamp(0, phys_h - 1);
                let raw = blurred[(sy * phys_w + x) as usize];
                (raw * 1.55).clamp(0.0, 0.86) * base_alpha
            } else {
                0.0
            };
            let out_a = fg_a + shadow_a * (1.0 - fg_a);
            let mix = |fg_c: u8, bg_c: f32| -> u32 {
                (f32::from(fg_c) * fg_a + bg_c * shadow_a * (1.0 - fg_a))
                    .round()
                    .clamp(0.0, 255.0) as u32
            };
            let alpha = (out_a * 255.0).round() as u32;
            let red = mix(cr, 6.0);
            let green = mix(cg, 8.0);
            let blue = mix(cb, 16.0);
            bytes.extend_from_slice(
                &((alpha << 24) | (red << 16) | (green << 8) | blue).to_ne_bytes(),
            );
        }
    }

    Some((logical_w, phys_w, phys_h, bytes))
}

fn blur_alpha_mask(mask: &[f32], w: i32, h: i32, radius: i32) -> Vec<f32> {
    if w <= 0 || h <= 0 || radius <= 0 {
        return mask.to_vec();
    }
    let mut temp = vec![0.0_f32; mask.len()];
    let mut out = mask.to_vec();
    let norm = 1.0 / (2 * radius + 1) as f32;
    let w_usize = w as usize;
    let h_usize = h as usize;
    let max_x = w - 1;
    let max_y = h - 1;
    for _ in 0..2 {
        // Horizontal O(w * h) sliding-window pass with edge clamping.
        for y in 0..h_usize {
            let row = y * w_usize;
            let mut sum = 0.0_f32;
            for k in -radius..=radius {
                sum += out[row + k.clamp(0, max_x) as usize];
            }
            temp[row] = sum * norm;
            for x in 1..w {
                let leave = (x - 1 - radius).clamp(0, max_x) as usize;
                let enter = (x + radius).clamp(0, max_x) as usize;
                sum += out[row + enter] - out[row + leave];
                temp[row + x as usize] = sum * norm;
            }
        }
        // Vertical O(w * h) sliding-window pass with edge clamping.
        for x in 0..w_usize {
            let mut sum = 0.0_f32;
            for k in -radius..=radius {
                sum += temp[k.clamp(0, max_y) as usize * w_usize + x];
            }
            out[x] = sum * norm;
            for y in 1..h {
                let leave = (y - 1 - radius).clamp(0, max_y) as usize;
                let enter = (y + radius).clamp(0, max_y) as usize;
                sum += temp[enter * w_usize + x] - temp[leave * w_usize + x];
                out[y as usize * w_usize + x] = sum * norm;
            }
        }
    }
    out
}

fn rasterize_fallback_ascii_raw(
    text: &str,
    max_width: i32,
    height: i32,
    density: f64,
    color: [u8; 4],
) -> Option<(i32, i32, i32, Vec<u8>)> {
    let unit = (density * 1.6).max(1.0);
    let step = (6.0 * unit).ceil() as i32;
    let phys_max_w = ((f64::from(max_width) * density).round() as i32).max(8);
    let max_chars = (phys_max_w / step.max(1)).max(1) as usize;
    let chars: Vec<char> = text.chars().take(max_chars).collect();
    if chars.is_empty() {
        return None;
    }
    let logical_w =
        (((chars.len() as i32 * step) as f64 / density).ceil() as i32).clamp(1, max_width);
    let phys_w = ((f64::from(logical_w) * density).round() as i32).max(4);
    let phys_h = ((f64::from(height) * density).round() as i32).max(8);
    let glyph_h = (7.0 * unit).round() as i32;
    let top = ((phys_h - glyph_h) / 2).max(0);
    let [cr, cg, cb, ca] = color;
    let base_alpha = f32::from(ca) / 255.0;
    let mut bytes = Vec::with_capacity((phys_w * phys_h * 4) as usize);
    for y in 0..phys_h {
        let row = ((f64::from(y - top) / unit).floor() as isize).clamp(-1, 7);
        for x in 0..phys_w {
            let cell = (x / step.max(1)) as usize;
            let col = ((f64::from(x % step.max(1)) / unit).floor() as isize).clamp(-1, 5);
            let on = (0..7).contains(&row)
                && (0..5).contains(&col)
                && chars
                    .get(cell)
                    .is_some_and(|&ch| (mini_glyph(ch)[row as usize] >> (4 - col)) & 1 != 0);
            let a = if on { base_alpha } else { 0.0 };
            let alpha = (a * 255.0).round() as u32;
            let red = (f32::from(cr) * a).round() as u32;
            let green = (f32::from(cg) * a).round() as u32;
            let blue = (f32::from(cb) * a).round() as u32;
            bytes.extend_from_slice(
                &((alpha << 24) | (red << 16) | (green << 8) | blue).to_ne_bytes(),
            );
        }
    }
    Some((logical_w, phys_w, phys_h, bytes))
}

fn mini_glyph(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' | '0' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 27, 17],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [6, 8, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 2, 12],
        '-' | '—' => [0, 0, 0, 31, 0, 0, 0],
        '.' | '…' => [0, 0, 0, 0, 0, 0, 21],
        '_' => [0, 0, 0, 0, 0, 0, 31],
        '/' => [1, 2, 2, 4, 8, 8, 16],
        ':' => [0, 4, 0, 0, 0, 4, 0],
        ' ' => [0; 7],
        _ => [14, 17, 1, 6, 4, 0, 4],
    }
}

#[derive(Clone, PartialEq, Eq)]
struct MonogramKey {
    seed: u64,
    initial: char,
    logical_size: i32,
    scale_milli: u32,
}

#[derive(Default)]
pub(super) struct MonogramCache {
    cached: Option<(MonogramKey, LabelImage)>,
}

const PALETTE: &[[u8; 3]] = &[
    [104, 122, 228],
    [142, 102, 224],
    [66, 158, 189],
    [82, 168, 134],
    [208, 124, 92],
    [194, 98, 148],
    [116, 142, 178],
];

fn hash_seed(seed: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in seed.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

impl MonogramCache {
    pub fn render(
        &mut self,
        seed: &str,
        label: &str,
        logical_size: i32,
        scale: Scale<f64>,
    ) -> &LabelImage {
        let density = scale.x.max(scale.y).clamp(0.5, 4.0);
        let initial = label
            .chars()
            .chain(seed.chars())
            .find(|ch| ch.is_alphanumeric())
            .map(|ch| ch.to_uppercase().next().unwrap_or(ch))
            .unwrap_or('W');
        let key = MonogramKey {
            seed: hash_seed(if seed.is_empty() { label } else { seed }),
            initial,
            logical_size: logical_size.max(12),
            scale_milli: (density * 1000.0).round() as u32,
        };
        if self.cached.as_ref().is_none_or(|(prev, _)| prev != &key) {
            let image = rasterize_monogram(&key, density);
            self.cached = Some((key, image));
        }
        &self.cached.as_ref().unwrap().1
    }
}

fn rasterize_monogram(key: &MonogramKey, density: f64) -> LabelImage {
    let size = ((f64::from(key.logical_size) * density).round() as i32).max(12);
    let radius = f64::from(size) * 0.27;
    let base = PALETTE[(key.seed as usize) % PALETTE.len()];

    let mut glyph_mask = vec![0.0_f32; (size * size) as usize];
    let system = FontSystem::global();
    let px = PxScale::from((size as f32 * 0.56).max(8.0));
    if let Some(ResolvedGlyph {
        font,
        glyph: glyph_id,
        ..
    }) = system.resolve(key.initial)
    {
        let glyph = glyph_id.with_scale(px);
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let gw = bounds.width();
            let gh = bounds.height();
            let dx = ((size as f32 - gw) * 0.5 - bounds.min.x).round() as i32;
            let dy = ((size as f32 - gh) * 0.5 - bounds.min.y).round() as i32;
            outlined.draw(|gx, gy, coverage| {
                let x = bounds.min.x as i32 + gx as i32 + dx;
                let y = bounds.min.y as i32 + gy as i32 + dy;
                if x >= 0 && x < size && y >= 0 && y < size {
                    glyph_mask[(y * size + x) as usize] = coverage.clamp(0.0, 1.0);
                }
            });
        }
    } else {
        let pattern = mini_glyph(key.initial);
        let unit = (f64::from(size) * 0.52 / 7.0).max(1.0);
        let gw = 5.0 * unit;
        let gh = 7.0 * unit;
        let left = (f64::from(size) - gw) * 0.5;
        let top = (f64::from(size) - gh) * 0.5;
        for y in 0..size {
            let row = ((f64::from(y) - top) / unit).floor() as isize;
            for x in 0..size {
                let col = ((f64::from(x) - left) / unit).floor() as isize;
                if (0..7).contains(&row)
                    && (0..5).contains(&col)
                    && (pattern[row as usize] >> (4 - col)) & 1 != 0
                {
                    glyph_mask[(y * size + x) as usize] = 1.0;
                }
            }
        }
    }

    let mut bytes = Vec::with_capacity((size * size * 4) as usize);
    let extent = f64::from(size);
    for y in 0..size {
        let py = f64::from(y) + 0.5;
        let sheen = 1.12 - 0.24 * (py / extent);
        for x in 0..size {
            let px_f = f64::from(x) + 0.5;
            let cx = px_f.clamp(radius, extent - radius);
            let cy = py.clamp(radius, extent - radius);
            let dist = (px_f - cx).hypot(py - cy) - radius;
            let bg_cov = (0.5 - dist).clamp(0.0, 1.0);
            let fg_cov = f64::from(glyph_mask[(y * size + x) as usize]);
            let [r, g, b] = std::array::from_fn(|i| {
                let bg = (f64::from(base[i]) * sheen).clamp(0.0, 255.0);
                let mixed = bg * (1.0 - fg_cov * 0.94) + 250.0 * (fg_cov * 0.94);
                (mixed * bg_cov).round() as u32
            });
            let alpha = (bg_cov * 255.0).round() as u32;
            bytes.extend_from_slice(&((alpha << 24) | (r << 16) | (g << 8) | b).to_ne_bytes());
        }
    }

    LabelImage {
        buffer: MemoryRenderBuffer::from_slice(
            &bytes,
            Fourcc::Argb8888,
            (size, size),
            1,
            Transform::Normal,
            None,
        ),
        physical: (size, size).into(),
        logical: (key.logical_size, key.logical_size).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fc_match_output_masks_variable_instance_bits_and_rejects_malformed_lines() {
        assert_eq!(
            parse_fc_match_output("/fonts/My Font Family.ttc\t65538\n"),
            Some((PathBuf::from("/fonts/My Font Family.ttc"), 2))
        );
        assert_eq!(parse_fc_match_output("\t0\n"), None);
        assert_eq!(parse_fc_match_output("/fonts/a.ttf\tnot-a-number\n"), None);
        assert_eq!(parse_fc_match_output(""), None);
    }

    #[test]
    fn label_and_monogram_caches_produce_non_empty_buffers_and_truncate() {
        let mut labels = LabelCache::default();
        let scale = Scale::from(2.0);
        let short = labels
            .render(
                "Cargo.toml — afar",
                180,
                22,
                13.0,
                scale,
                [245, 246, 252, 255],
            )
            .expect("label renders");
        assert!(short.logical_size().w > 0 && short.logical_size().w <= 180);
        assert_eq!(short.logical_size().h, 22);

        let long = labels
            .render(
                "Very long window title with 中文标题测试 that must truncate cleanly with an ellipsis",
                96,
                22,
                13.0,
                scale,
                [245, 246, 252, 255],
            )
            .expect("truncated label renders");
        assert!(long.logical_size().w <= 96);

        let mut monograms = MonogramCache::default();
        let badge = monograms.render("org.afar.terminal", "终端 Terminal", 24, scale);
        assert_eq!(badge.logical_size(), (24, 24).into());
    }
}
