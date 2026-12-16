//! QR-Codes aus Fotos, Screenshots und Kamerabildern.

use std::{
    fmt,
    io::Cursor,
    panic::{catch_unwind, AssertUnwindSafe},
};

use image::{
    imageops,
    DynamicImage, GrayImage, ImageError, ImageReader, Limits,
};

/// Reicht für 50-Megapixel-Fotos (RGB) und begrenzt Dekompressionsbomben.
const MAX_DECODE_ALLOC: u64 = 192 * 1024 * 1024;
const MAX_EDGE: u32 = 30_000;
/// Mehr Auflösung bringt rqrr nichts mehr, kostet aber je Versuch Speicher und Zeit.
const MAX_SEARCH_EDGE: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QrError {
    UnsupportedFormat,
    TooLarge,
    Damaged,
    NotFound,
}

impl fmt::Display for QrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedFormat => "Bildformat nicht unterstützt (nur PNG und JPEG)",
            Self::TooLarge => "Das Bild ist zu groß",
            Self::Damaged => "Das Bild ist beschädigt oder unvollständig",
            Self::NotFound => "Im Bild wurde kein lesbarer QR-Code gefunden",
        })
    }
}

impl std::error::Error for QrError {}

/// Sucht in einem PNG- oder JPEG-Bild nach einem QR-Code und gibt dessen Text zurück.
/// Bei mehreren Codes wird eine WireGuard-Konfiguration bevorzugt.
///
/// Rechnet bei großen Fotos bis zu einige Sekunden; nicht auf dem UI- oder Tokio-Thread aufrufen.
pub fn decode_qr_image(bytes: &[u8]) -> Result<String, QrError> {
    // Die Dekoder sollen bei kaputten Eingaben nicht in Panik geraten, kommen aber mit Daten von außen in Berührung.
    let img = catch_unwind(|| load(bytes)).unwrap_or(Err(QrError::Damaged))?;

    // Farbige Codes (hellblau, gelb) heben sich in der Helligkeit kaum vom weißen Grund ab, im dunkelsten Farbkanal schon.
    let darkest = img.color().has_color().then(|| darkest_channel(&img));
    let gray = if !img.color().has_alpha() {
        search(&img.into_luma8())
    } else {
        let la = img.into_luma_alpha8();
        let mut backgrounds = vec![255];
        if la.pixels().any(|p| p.0[1] < 255) {
            // Weißer Code auf durchsichtigem Grund
            backgrounds.push(0);
        }
        backgrounds.into_iter().find_map(|background: u32| {
            let flat = GrayImage::from_raw(
                la.width(),
                la.height(),
                la.pixels()
                    .map(|p| {
                        let (l, a) = (u32::from(p.0[0]), u32::from(p.0[1]));
                        ((l * a + background * (255 - a)) / 255) as u8
                    })
                    .collect(),
            )?;
            search(&flat)
        })
    };
    gray.or_else(|| search(&darkest?)).ok_or(QrError::NotFound)
}

/// Kleinster der drei Farbwerte je Bildpunkt, durchsichtige Stellen weiß. Große Fotos werden dafür verkleinert,
/// damit neben dem Helligkeitsbild keine zweite Kopie in voller Größe entsteht.
fn darkest_channel(img: &DynamicImage) -> GrayImage {
    const EDGE: u32 = 2400;
    let rgba = if img.width().max(img.height()) > EDGE { img.thumbnail(EDGE, EDGE).into_rgba8() } else { img.to_rgba8() };
    GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0.map(u32::from);
        image::Luma([((r.min(g).min(b) * a + 255 * (255 - a)) / 255) as u8])
    })
}

fn load(bytes: &[u8]) -> Result<DynamicImage, QrError> {
    let mut reader =
        ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| QrError::Damaged)?;
    if reader.format().is_none() {
        return Err(QrError::UnsupportedFormat);
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    reader.limits(limits);
    reader.decode().map_err(|e| match e {
        ImageError::Unsupported(_) => QrError::UnsupportedFormat,
        ImageError::Limits(_) => QrError::TooLarge,
        _ => QrError::Damaged,
    })
}

/// Gründliche Suche in einem Standbild. Mehrere Maßstäbe, weil Verkleinern Rauschen und Moiré
/// wegmittelt, die volle Auflösung kleine Codes in großen Fotos findet und Vergrößern bei wenigen
/// Pixeln je Modul hilft.
fn search(img: &GrayImage) -> Option<String> {
    let edge = img.width().max(img.height());
    let mut edges = if edge > 1600 {
        vec![1600, 1000, 2400, MAX_SEARCH_EDGE, 640]
    } else {
        vec![edge, edge * 2 / 3]
    };
    edges.iter_mut().for_each(|e| *e = (*e).min(edge));
    edges.dedup();
    for target in edges {
        let found =
            if target == edge { attempt(&Plane::from(img)) } else { attempt(&Plane::from(&shrink(img, target))) };
        if found.is_some() {
            return found;
        }
    }

    // Letzte Stufe für Bilder, in denen gar keine Lage erkannt wurde: alles vergrößern.
    let base = if edge > 1600 { &shrink(img, 1600) } else { img };
    let plane = Plane::from(base);
    let whole = Region { x: 0, y: 0, w: plane.width, h: plane.height };
    let longest = plane.width.max(plane.height);
    [3, 2, 4]
        .into_iter()
        .filter(|factor| longest * factor <= MAX_SEARCH_EDGE as usize)
        .flat_map(|factor| [(factor, 0), (factor, 0xff)])
        .find_map(|(factor, invert)| {
            let (w, h, data) = enlarge(&plane, &whole, (factor * 256) as u32);
            read_binarized(&Plane { width: w, height: h, stride: w, data: &data }, invert, FINE)
        })
}

fn shrink(img: &GrayImage, edge: u32) -> GrayImage {
    let current = u64::from(img.width().max(img.height()));
    let scale = |v: u32| ((u64::from(v) * u64::from(edge) / current) as u32).max(1);
    imageops::thumbnail(img, scale(img.width()), scale(img.height()))
}

/// Sucht in einem Helligkeitsbild (Y-Ebene der Kamera); ausgelegt auf laufende Kamerabilder bis 1920×1080.
/// `row_stride` ist der Abstand zweier Zeilen in Byte, die letzte Zeile darf kürzer sein.
pub fn decode_qr_luma(width: usize, height: usize, row_stride: usize, y: &[u8]) -> Option<String> {
    if width == 0 || height == 0 || row_stride < width {
        return None;
    }
    let needed = (height - 1).checked_mul(row_stride)?.checked_add(width)?;
    if y.len() < needed {
        return None;
    }
    if width.max(height) > 2000 {
        let packed = crate::frame::pack_plane(width, height, row_stride, 1, y)?;
        let img = GrayImage::from_raw(width.try_into().ok()?, height.try_into().ok()?, packed)?;
        return attempt(&Plane::from(&shrink(&img, 1600)));
    }
    let plane = Plane { width, height, stride: row_stride, data: y };
    attempt(&plane).or_else(|| {
        // Gezielt wird auf die Bildmitte; dort lohnt die doppelte Auflösung auch ohne erkannte Lage.
        let side = width.min(height);
        let center = Region { x: (width - side) / 2, y: (height - side) / 2, w: side, h: side };
        let (w, h, data) = enlarge(&plane, &center, 512);
        read_binarized(&Plane { width: w, height: h, stride: w, data: &data }, 0, FINE)
    })
}

struct Plane<'a> {
    width: usize,
    height: usize,
    stride: usize,
    data: &'a [u8],
}

impl Plane<'_> {
    /// Bildpunkte ohne Zeilenabstand.
    fn packed(&self) -> Vec<u8> {
        if self.stride == self.width {
            return self.data[..self.width * self.height].to_vec();
        }
        (0..self.height).flat_map(|y| &self.data[y * self.stride..][..self.width]).copied().collect()
    }
}

impl<'a> From<&'a GrayImage> for Plane<'a> {
    fn from(img: &'a GrayImage) -> Self {
        let width = img.width() as usize;
        Self { width, height: img.height() as usize, stride: width, data: img.as_raw() }
    }
}

struct Region {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Schwelle für „schwarz“: Anteil des Mittelwerts in einem Fenster von ±(Kantenlänge / `divisor`).
#[derive(Clone, Copy)]
struct Threshold {
    divisor: usize,
    percent: u64,
}

const COARSE: Threshold = Threshold { divisor: 16, percent: 90 };
const FINE: Threshold = Threshold { divisor: 24, percent: 95 };
/// Für ausgeschnittene Codes: Fenster etwa so groß wie ein Suchmuster, Schwelle unempfindlicher gegen Rauschen.
const CROPPED: [Threshold; 2] = [Threshold { divisor: 12, percent: 93 }, Threshold { divisor: 8, percent: 85 }];
const CROP_EDGES: [usize; 2] = [1400, 1000];
const MAX_REGIONS: usize = 3;

/// Zwei Leser mit unterschiedlichen Stärken: rxing (ZXing) ist schnell und kommt mit schrägen, unscharfen und
/// gestalteten Codes (runde Module, Logo) zurecht, rqrr liest manche stark verrauschten Bilder, an denen rxing
/// scheitert. Beide bekommen dieselbe Schwarz-Weiß-Umwandlung, weil ihre eigene bei farbigen Codes mit wenig
/// Kontrast (hellblau auf Weiß) versagt.
///
/// Normal und invertiert (heller Code auf dunklem Grund). rqrr rechnet mit ganzzahligen Eckpunkten,
/// was bei dichten Codes und wenigen Pixeln je Modul zu ungenau ist. Ist die Lage eines Codes erkannt,
/// der Inhalt aber nicht lesbar, wird deshalb nur dieser Ausschnitt vergrößert und erneut gelesen.
fn attempt(plane: &Plane) -> Option<String> {
    let mut other = None;
    // Fremde Codes im Bild nur nehmen, wenn sich kein WireGuard-Code findet.
    let mut keep = |text: Option<String>| match text {
        Some(text) if is_wireguard(&text) => Some(text),
        Some(text) => {
            other.get_or_insert(text);
            None
        }
        None => None,
    };
    if let Some(text) = keep(zxing(plane.width, plane.height, plane.packed())) {
        return Some(text);
    }
    for invert in [0, 0xff] {
        let bits = binarize(plane, invert, COARSE);
        if let Some(text) = keep(bits.as_ref().and_then(|b| zxing(plane.width, plane.height, b.clone()))) {
            return Some(text);
        }
        let found = bits.map(|b| detect(plane.width, plane.height, &b)).unwrap_or_default();
        if let Some(text) = keep(found.text) {
            return Some(text);
        }
        for region in found.unreadable.iter().take(MAX_REGIONS) {
            for edge in CROP_EDGES {
                let scale = (edge * 256 / region.w.max(region.h)).clamp(256, 6 * 256);
                let (w, h, data) = enlarge(plane, region, scale as u32);
                let crop = Plane { width: w, height: h, stride: w, data: &data };
                for threshold in CROPPED {
                    if let Some(text) = keep(read_binarized(&crop, invert, threshold)) {
                        return Some(text);
                    }
                }
            }
        }
    }
    other
}

fn is_wireguard(text: &str) -> bool {
    text.to_ascii_lowercase().contains("[interface]")
}

/// Ein Durchgang mit beiden Lesern auf derselben Schwarz-Weiß-Umwandlung.
fn read_binarized(plane: &Plane, invert: u8, threshold: Threshold) -> Option<String> {
    let bits = binarize(plane, invert, threshold)?;
    let (w, h) = (plane.width, plane.height);
    match zxing(w, h, bits.clone()) {
        Some(text) if is_wireguard(&text) => Some(text),
        other => detect(w, h, &bits).text.or(other),
    }
}

/// rxing auf einem dicht gepackten Helligkeitsbild.
fn zxing(width: usize, height: usize, luma: Vec<u8>) -> Option<String> {
    use rxing::{common::HybridBinarizer, BinaryBitmap, DecodeHintValue, DecodeHints, Luma8LuminanceSource, Reader};

    let (w, h) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    if width < 21 || height < 21 || luma.len() != width * height {
        return None;
    }
    // Wie rqrr kommt auch dieser Leser mit Daten von außen in Berührung und darf die App nicht mitreißen.
    catch_unwind(AssertUnwindSafe(|| {
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(Luma8LuminanceSource::new(luma, w, h).ok()?));
        let hints = DecodeHints::default().with(DecodeHintValue::TryHarder(true));
        let result = rxing::qrcode::cpp_port::QrReader.decode_with_hints(&mut bitmap, &hints).ok()?;
        Some(result.getText().to_owned())
    }))
    .ok()
    .flatten()
}

/// Bilinear vergrößerter Ausschnitt; `scale` in 1/256, mindestens 256.
fn enlarge(plane: &Plane, region: &Region, scale: u32) -> (usize, usize, Vec<u8>) {
    let target = |v: usize| (v * scale as usize / 256).max(1);
    let (w, h) = (target(region.w), target(region.h));
    // Je Zielpunkt: linker Nachbar, rechter Nachbar, Gewicht des rechten (0..=255)
    let axis = |len: usize, out: usize| -> Vec<(usize, usize, u32)> {
        (0..out)
            .map(|i| {
                // Mitte des Zielpixels im Quellbild, in 1/256 Pixel
                let pos = ((2 * i + 1) * len * 128 / out).saturating_sub(128);
                let a = (pos / 256).min(len - 1);
                (a, (a + 1).min(len - 1), (pos % 256) as u32)
            })
            .collect()
    };
    let columns = axis(region.w, w);
    let mut out = Vec::with_capacity(w * h);
    for (top, bottom, fy) in axis(region.h, h) {
        let row = |y: usize| &plane.data[(region.y + y) * plane.stride + region.x..][..region.w];
        let (top, bottom) = (row(top), row(bottom));
        out.extend(columns.iter().map(|&(a, b, fx)| {
            let mix = |r: &[u8]| u32::from(r[a]) * (256 - fx) + u32::from(r[b]) * fx;
            ((mix(top) * (256 - fy) + mix(bottom) * fy) >> 16) as u8
        }));
    }
    (w, h, out)
}

#[derive(Default)]
struct Detection {
    text: Option<String>,
    /// Erkannte, aber nicht lesbare Codes
    unreadable: Vec<Region>,
}

/// Schwarz-Weiß-Umwandlung mit örtlicher Schwelle: 0 für dunkle, 255 für helle Bildpunkte, dicht gepackt.
/// `invert` wird per XOR auf jeden Bildpunkt angewendet (0 oder 0xff).
fn binarize(plane: &Plane, invert: u8, threshold: Threshold) -> Option<Vec<u8>> {
    let (w, h) = (plane.width, plane.height);
    if w < 21 || h < 21 {
        return None;
    }

    // Summentabelle mit einer Nullzeile und -spalte. Überlauf ist unschädlich: gebraucht werden nur
    // Differenzen über ein Fenster, und die passen in u32.
    let mut sums = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let row = &plane.data[y * plane.stride..][..w];
        let (above, current) = sums[y * (w + 1)..].split_at_mut(w + 1);
        let mut total = 0u32;
        for (x, v) in row.iter().enumerate() {
            total = total.wrapping_add(u32::from(v ^ invert));
            current[x + 1] = above[x + 1].wrapping_add(total);
        }
    }
    let radius = (w.max(h) / threshold.divisor).max(8);
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(radius) * (w + 1), (y + radius + 1).min(h) * (w + 1));
        let rows = ((y1 - y0) / (w + 1)) as u64;
        let row = &plane.data[y * plane.stride..][..w];
        out.extend(row.iter().enumerate().map(|(x, v)| {
            let (x0, x1) = (x.saturating_sub(radius), (x + radius + 1).min(w));
            let sum = sums[y1 + x1].wrapping_sub(sums[y1 + x0]).wrapping_sub(sums[y0 + x1]).wrapping_add(sums[y0 + x0]);
            let count = (x1 - x0) as u64 * rows;
            if u64::from(v ^ invert) * count * 100 < u64::from(sum) * threshold.percent { 0 } else { 255 }
        }));
    }
    Some(out)
}

/// Ein Suchlauf von rqrr auf einem Bild aus [`binarize`].
fn detect(w: usize, h: usize, bits: &[u8]) -> Detection {
    // Weißer Rand, weil randlos zugeschnittene Codes sonst nicht gefunden werden.
    let pad = (w.min(h) / 20).clamp(8, 32);
    // rqrr prüft Geometrie mit assert!; bei entarteten Mustern darf das nicht bis zur App durchschlagen.
    catch_unwind(AssertUnwindSafe(|| {
        let mut prepared = rqrr::PreparedImage::prepare_from_bitmap(w + 2 * pad, h + 2 * pad, |px, py| {
            match (px.checked_sub(pad), py.checked_sub(pad)) {
                (Some(x), Some(y)) if x < w && y < h => bits[y * w + x] == 0,
                _ => false,
            }
        });
        let mut result = Detection::default();
        for grid in prepared.detect_grids() {
            match grid.decode() {
                Ok((_, text)) => {
                    if is_wireguard(&text) {
                        result.text = Some(text);
                        return result;
                    }
                    result.text.get_or_insert(text);
                }
                Err(_) => result.unreadable.extend(region_around(&grid.bounds, pad, w, h)),
            }
        }
        result
    }))
    .unwrap_or_default()
}

/// Umgebendes Rechteck mit Zuschlag für die Ruhezone und ungenaue Ecken, auf das Bild begrenzt.
fn region_around(bounds: &[rqrr::Point; 4], pad: usize, w: usize, h: usize) -> Option<Region> {
    let span = |values: [i32; 4], limit: usize| {
        let min = i64::from(*values.iter().min()?) - pad as i64;
        let max = i64::from(*values.iter().max()?) - pad as i64;
        let margin = (max - min) / 6;
        let start = (min - margin).clamp(0, limit as i64) as usize;
        let end = (max + margin).clamp(0, limit as i64) as usize;
        (end.saturating_sub(start) >= 21).then_some((start, end - start))
    };
    let (x, rw) = span(bounds.map(|p| p.x), w)?;
    let (y, rh) = span(bounds.map(|p| p.y), h)?;
    Some(Region { x, y, w: rw, h: rh })
}
