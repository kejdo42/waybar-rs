//! Image and SVG icon rasterization with a per-frame cache.
//!
//! Waybar modules embed PNG files, SVG files and named symbolic icons from
//! the desktop icon theme. Both formats are decoded directly in-process:
//! PNG through tiny-skia and SVG through resvg/usvg. Symbolic icons are
//! rendered from their alpha coverage and tinted with the CSS foreground
//! color, matching GTK's symbolic recoloring.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use tiny_skia::{Pixmap, PixmapPaint, Transform};

use crate::css::color::Rgba;

/// Where a node's image comes from.
#[derive(Clone, Debug)]
pub enum ImageSource {
    /// A file path (SVG, SVGZ, or PNG).
    File(PathBuf),
    /// In-memory bytes with a stable cache key (for icons embedded in configs
    /// or bundled resources).
    Data { key: String, bytes: Arc<[u8]> },
    /// Raw straight RGBA8 pixels (SNI pixmaps, `image` module textures).
    Pixels {
        key: String,
        width: u32,
        height: u32,
        pixels: Arc<[u8]>,
    },
}

impl ImageSource {
    pub fn data(key: impl Into<String>, bytes: impl Into<Arc<[u8]>>) -> Self {
        Self::Data {
            key: key.into(),
            bytes: bytes.into(),
        }
    }

    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::File(path.into())
    }

    pub fn pixels(
        key: impl Into<String>,
        width: u32,
        height: u32,
        pixels: impl Into<Arc<[u8]>>,
    ) -> Self {
        Self::Pixels {
            key: key.into(),
            width,
            height,
            pixels: pixels.into(),
        }
    }

    fn same_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => a == b,
            (Self::Data { key: a, .. }, Self::Data { key: b, .. }) => a == b,
            (Self::Pixels { key: a, .. }, Self::Pixels { key: b, .. }) => a == b,
            _ => false,
        }
    }
}

impl PartialEq for ImageSource {
    fn eq(&self, other: &Self) -> bool {
        self.same_identity(other)
    }
}

impl Eq for ImageSource {}

impl Hash for ImageSource {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::File(path) => {
                0u8.hash(state);
                path.hash(state);
            }
            Self::Data { key, .. } => {
                1u8.hash(state);
                key.hash(state);
            }
            Self::Pixels { key, .. } => {
                2u8.hash(state);
                key.hash(state);
            }
        }
    }
}

/// How a source is fitted into the requested pixel box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImageFit {
    /// Preserve aspect ratio and letterbox inside the box (icons/images).
    #[default]
    Contain,
    /// Scale each axis independently to fill the box (CSS `background-size`
    /// lengths/percentages, and proportional boxes where aspect matches).
    Stretch,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    source: ImageSource,
    width: u32,
    height: u32,
    tint: Option<[u8; 4]>,
    fit: ImageFit,
}

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_SIZES: usize = 512;

/// Decoded image cache. Entries are keyed by source, pixel size and tint.
#[derive(Default)]
pub struct ImageCache {
    entries: HashMap<CacheKey, Arc<Pixmap>>,
    order: VecDeque<CacheKey>,
    sizes: HashMap<ImageSource, (u32, u32)>,
}

impl ImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.sizes.clear();
    }

    fn insert_entry(&mut self, key: CacheKey, pixmap: Arc<Pixmap>) {
        if !self.entries.contains_key(&key) {
            while self.order.len() >= MAX_CACHE_ENTRIES {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, pixmap);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Decodes/renders `source` at `width` × `height` pixels and applies an
    /// optional symbolic color tint.
    pub fn get(
        &mut self,
        source: &ImageSource,
        width: u32,
        height: u32,
        tint: Option<Rgba>,
    ) -> Option<Arc<Pixmap>> {
        self.get_fit(source, width, height, tint, ImageFit::Contain)
    }

    /// Decodes/renders `source` into `width` × `height` using `fit`.
    pub fn get_fit(
        &mut self,
        source: &ImageSource,
        width: u32,
        height: u32,
        tint: Option<Rgba>,
        fit: ImageFit,
    ) -> Option<Arc<Pixmap>> {
        if width == 0 || height == 0 {
            return None;
        }
        let tint = tint.map(|color| color.to_rgba8());
        let key = CacheKey {
            source: source.clone(),
            width,
            height,
            tint,
            fit,
        };
        if let Some(pixmap) = self.entries.get(&key) {
            return Some(Arc::clone(pixmap));
        }

        let (bytes, resources_dir, path_hint) = match source {
            ImageSource::File(path) => {
                let bytes = std::fs::read(path).ok()?;
                let parent = path.parent().map(PathBuf::from);
                (bytes, parent, Some(path.as_path()))
            }
            ImageSource::Data { bytes, .. } => (bytes.to_vec(), None, None),
            ImageSource::Pixels {
                width: pixel_width,
                height: pixel_height,
                pixels,
                ..
            } => {
                let raw = rgba_to_pixmap(*pixel_width, *pixel_height, pixels)?;
                let mut pixmap = match fit {
                    ImageFit::Contain => scale_pixmap(&raw, width, height)?,
                    ImageFit::Stretch => scale_pixmap_stretch(&raw, width, height)?,
                };
                if let Some([r, g, b, a]) = tint {
                    apply_tint(&mut pixmap, [r, g, b, a]);
                }
                let pixmap = Arc::new(pixmap);
                self.insert_entry(key, Arc::clone(&pixmap));
                return Some(pixmap);
            }
        };

        let mut pixmap = if is_svg(&bytes, path_hint) {
            match fit {
                ImageFit::Contain => rasterize_svg(&bytes, resources_dir, width, height)?,
                ImageFit::Stretch => rasterize_svg_stretch(&bytes, resources_dir, width, height)?,
            }
        } else {
            match fit {
                ImageFit::Contain => rasterize_png(&bytes, width, height)?,
                ImageFit::Stretch => rasterize_png_stretch(&bytes, width, height)?,
            }
        };
        if let Some([r, g, b, a]) = tint {
            apply_tint(&mut pixmap, [r, g, b, a]);
        }
        let pixmap = Arc::new(pixmap);
        self.insert_entry(key, Arc::clone(&pixmap));
        Some(pixmap)
    }

    /// Intrinsic pixel dimensions of `source` (PNG IHDR or SVG document
    /// size), cached independently of the rasterized size.
    pub fn intrinsic_size(&mut self, source: &ImageSource) -> Option<(u32, u32)> {
        if let Some(size) = self.sizes.get(source) {
            return Some(*size);
        }
        let size = match source {
            ImageSource::Pixels { width, height, .. } => Some((*width, *height)),
            ImageSource::File(path) => {
                let bytes = std::fs::read(path).ok()?;
                let parent = path.parent().map(PathBuf::from);
                intrinsic_size_from_bytes(&bytes, Some(path.as_path()), parent.as_deref())
            }
            ImageSource::Data { bytes, .. } => intrinsic_size_from_bytes(bytes, None, None),
        }?;
        let size = (size.0.max(1), size.1.max(1));
        if self.sizes.len() >= MAX_SIZES {
            self.sizes.clear();
        }
        self.sizes.insert(source.clone(), size);
        Some(size)
    }
}

/// Converts straight RGBA8 pixels into a premultiplied tiny-skia pixmap.
fn rgba_to_pixmap(width: u32, height: u32, pixels: &[u8]) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = width as usize * height as usize * 4;
    if pixels.len() < expected {
        return None;
    }
    let mut data = Vec::with_capacity(expected);
    for pixel in pixels[..expected].as_chunks::<4>().0 {
        let alpha = u32::from(pixel[3]);
        data.push((u32::from(pixel[0]) * alpha / 255) as u8);
        data.push((u32::from(pixel[1]) * alpha / 255) as u8);
        data.push((u32::from(pixel[2]) * alpha / 255) as u8);
        data.push(pixel[3]);
    }
    Pixmap::from_vec(data, tiny_skia::IntSize::from_wh(width, height)?)
}

/// Scales a decoded pixmap into a `width` × `height` box preserving aspect.
fn scale_pixmap(decoded: &Pixmap, width: u32, height: u32) -> Option<Pixmap> {
    if decoded.width() == width && decoded.height() == height {
        let mut copy = Pixmap::new(width, height)?;
        copy.draw_pixmap(
            0,
            0,
            decoded.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        return Some(copy);
    }
    let mut pixmap = Pixmap::new(width, height)?;
    let target_w = width as f32;
    let target_h = height as f32;
    let source_w = decoded.width() as f32;
    let source_h = decoded.height() as f32;
    if source_w <= 0.0 || source_h <= 0.0 {
        return None;
    }
    let scale = (target_w / source_w).min(target_h / source_h);
    let offset_x = (target_w - source_w * scale) / 2.0;
    let offset_y = (target_h - source_h * scale) / 2.0;
    let transform = Transform::from_row(scale, 0.0, 0.0, scale, offset_x, offset_y);
    pixmap.draw_pixmap(
        0,
        0,
        decoded.as_ref(),
        &PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..PixmapPaint::default()
        },
        transform,
        None,
    );
    Some(pixmap)
}

/// Scales a decoded pixmap to exactly `width` × `height` (CSS
/// `background-size` stretches rather than letterboxes).
fn scale_pixmap_stretch(decoded: &Pixmap, width: u32, height: u32) -> Option<Pixmap> {
    let source_w = decoded.width();
    let source_h = decoded.height();
    if source_w == 0 || source_h == 0 {
        return None;
    }
    if source_w == width && source_h == height {
        let mut copy = Pixmap::new(width, height)?;
        copy.draw_pixmap(
            0,
            0,
            decoded.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        return Some(copy);
    }
    let sx = width as f32 / source_w as f32;
    let sy = height as f32 / source_h as f32;
    let mut pixmap = Pixmap::new(width, height)?;
    pixmap.draw_pixmap(
        0,
        0,
        decoded.as_ref(),
        &PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..PixmapPaint::default()
        },
        Transform::from_row(sx, 0.0, 0.0, sy, 0.0, 0.0),
        None,
    );
    Some(pixmap)
}

/// System font database for SVGs that actually contain text: loading it is
/// deferred until such an icon is parsed so ordinary icon themes stay lean.
fn system_fontdb() -> Arc<resvg::usvg::fontdb::Database> {
    static DB: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    Arc::clone(DB.get_or_init(|| {
        let mut database = resvg::usvg::fontdb::Database::new();
        database.load_system_fonts();
        Arc::new(database)
    }))
}

fn svg_contains_text(bytes: &[u8]) -> bool {
    bytes
        .windows(5)
        .any(|window| window.eq_ignore_ascii_case(b"<text"))
        || bytes
            .windows(6)
            .any(|window| window.eq_ignore_ascii_case(b"<tspan"))
}

fn svg_options(resources_dir: Option<PathBuf>, bytes: &[u8]) -> resvg::usvg::Options<'static> {
    let mut options = resvg::usvg::Options {
        resources_dir,
        ..Default::default()
    };
    if svg_contains_text(bytes) {
        options.fontdb = system_fontdb();
    }
    options
}

fn rasterize_svg_stretch(
    bytes: &[u8],
    resources_dir: Option<PathBuf>,
    width: u32,
    height: u32,
) -> Option<Pixmap> {
    let options = svg_options(resources_dir, bytes);
    let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
    let source = tree.size();
    if source.width() <= 0.0 || source.height() <= 0.0 {
        return None;
    }
    let sx = width as f32 / source.width();
    let sy = height as f32 / source.height();
    let mut pixmap = Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        Transform::from_row(sx, 0.0, 0.0, sy, 0.0, 0.0),
        &mut pixmap.as_mut(),
    );
    Some(pixmap)
}

fn rasterize_png_stretch(bytes: &[u8], width: u32, height: u32) -> Option<Pixmap> {
    let decoded = Pixmap::decode_png(bytes).ok()?;
    scale_pixmap_stretch(&decoded, width, height)
}

fn intrinsic_size_from_bytes(
    bytes: &[u8],
    path_hint: Option<&std::path::Path>,
    resources_dir: Option<&std::path::Path>,
) -> Option<(u32, u32)> {
    if is_svg(bytes, path_hint) {
        let options = svg_options(resources_dir.map(PathBuf::from), bytes);
        let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
        let size = tree.size();
        if size.width() <= 0.0 || size.height() <= 0.0 {
            return None;
        }
        return Some((
            size.width().round().max(1.0) as u32,
            size.height().round().max(1.0) as u32,
        ));
    }
    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() >= 24 && &bytes[..8] == PNG_SIGNATURE {
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        if width > 0 && height > 0 {
            return Some((width, height));
        }
    }
    None
}

fn is_svg(bytes: &[u8], path: Option<&std::path::Path>) -> bool {
    if let Some(path) = path
        && let Some(ext) = path.extension().and_then(|ext| ext.to_str())
    {
        let lower = ext.to_ascii_lowercase();
        if lower == "svg" || lower == "svgz" {
            return true;
        }
        if lower == "png" {
            return false;
        }
    }
    let prefix = &bytes[..bytes.len().min(512)];
    if prefix.starts_with(&[0x89, b'P', b'N', b'G']) {
        return false;
    }
    if prefix.starts_with(&[0x1f, 0x8b]) {
        return true;
    }
    let text = String::from_utf8_lossy(prefix);
    let trimmed = text.trim_start();
    trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && text.contains("<svg"))
}

fn rasterize_svg(
    bytes: &[u8],
    resources_dir: Option<PathBuf>,
    width: u32,
    height: u32,
) -> Option<Pixmap> {
    let options = svg_options(resources_dir, bytes);
    let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
    let source = tree.size();
    if source.width() <= 0.0 || source.height() <= 0.0 {
        return None;
    }
    let target_w = width as f32;
    let target_h = height as f32;
    let scale = (target_w / source.width()).min(target_h / source.height());
    let rendered_w = source.width() * scale;
    let rendered_h = source.height() * scale;
    let offset_x = (target_w - rendered_w) / 2.0;
    let offset_y = (target_h - rendered_h) / 2.0;

    let mut pixmap = Pixmap::new(width, height)?;
    let transform = Transform::from_row(scale, 0.0, 0.0, scale, offset_x, offset_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap)
}

fn rasterize_png(bytes: &[u8], width: u32, height: u32) -> Option<Pixmap> {
    let decoded = Pixmap::decode_png(bytes).ok()?;
    scale_pixmap(&decoded, width, height)
}

/// Replaces RGB with a uniform straight color while preserving the rendered
/// alpha coverage. The output remains premultiplied RGBA8 for tiny-skia.
fn apply_tint(pixmap: &mut Pixmap, color: [u8; 4]) {
    let [r, g, b, a] = color;
    for pixel in pixmap.data_mut().as_chunks_mut::<4>().0 {
        let coverage = u32::from(pixel[3]);
        let out_alpha = (u32::from(a) * coverage / 255) as u8;
        let out_alpha_u32 = u32::from(out_alpha);
        pixel[0] = (u32::from(r) * out_alpha_u32 / 255) as u8;
        pixel[1] = (u32::from(g) * out_alpha_u32 / 255) as u8;
        pixel[2] = (u32::from(b) * out_alpha_u32 / 255) as u8;
        pixel[3] = out_alpha;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16" fill="#ff0000"/></svg>"##;

    fn encode_png(pixmap: &Pixmap) -> Vec<u8> {
        pixmap.encode_png().expect("encode png")
    }

    #[test]
    fn svg_is_rasterized_and_cached() {
        let source = ImageSource::data("square.svg", SQUARE_SVG.to_vec());
        let mut cache = ImageCache::new();
        let first = cache.get(&source, 16, 16, None).expect("svg render");
        let pixel = first.pixel(8, 8).unwrap();
        assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (255, 0, 0));
        assert_eq!(cache.len(), 1);
        let second = cache.get(&source, 16, 16, None).expect("cached");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn symbolic_svg_is_recolored_from_coverage() {
        let source = ImageSource::data("square.svg", SQUARE_SVG.to_vec());
        let mut cache = ImageCache::new();
        let tint = Rgba::from_rgba8(0, 128, 255, 255);
        let pixmap = cache.get(&source, 16, 16, Some(tint)).expect("render");
        let pixel = pixmap.pixel(8, 8).unwrap();
        assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (0, 128, 255));
        assert_eq!(pixel.alpha(), 255);
    }

    #[test]
    fn png_is_decoded_and_scaled() {
        let mut original = Pixmap::new(4, 4).unwrap();
        original.fill(tiny_skia::Color::from_rgba8(0, 255, 0, 255));
        let bytes = encode_png(&original);
        let source = ImageSource::data("green.png", bytes);
        let mut cache = ImageCache::new();
        let pixmap = cache.get(&source, 8, 8, None).expect("png render");
        assert_eq!(pixmap.width(), 8);
        assert_eq!(pixmap.height(), 8);
        let pixel = pixmap.pixel(4, 4).unwrap();
        assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (0, 255, 0));
    }

    #[test]
    fn intrinsic_size_and_stretch_fit() {
        let source = ImageSource::data(
            "wide.svg",
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 20 10"><rect width="20" height="10" fill="#ff0000"/></svg>"##.to_vec(),
        );
        let mut cache = ImageCache::new();
        assert_eq!(cache.intrinsic_size(&source), Some((20, 10)));
        let stretched = cache
            .get_fit(&source, 40, 40, None, ImageFit::Stretch)
            .expect("stretch");
        assert_eq!((stretched.width(), stretched.height()), (40, 40));
        assert_eq!(stretched.pixel(20, 20).unwrap().red(), 255);
        let contained = cache
            .get_fit(&source, 40, 40, None, ImageFit::Contain)
            .expect("contain");
        assert_eq!(contained.pixel(20, 4).unwrap().alpha(), 0);
        assert_eq!(contained.pixel(20, 20).unwrap().red(), 255);

        let mut png = Pixmap::new(6, 3).unwrap();
        png.fill(tiny_skia::Color::from_rgba8(0, 255, 0, 255));
        let png_source = ImageSource::data("wide.png", encode_png(&png));
        assert_eq!(cache.intrinsic_size(&png_source), Some((6, 3)));
    }

    #[test]
    fn missing_file_is_none() {
        let source = ImageSource::file("/definitely/not/here/icon.svg");
        let mut cache = ImageCache::new();
        assert!(cache.get(&source, 16, 16, None).is_none());
    }
}
