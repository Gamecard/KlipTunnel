//! Testbilder: klassische und gestaltete QR-Codes, künstlich verschlechtert. Gemeinsam für Tests und Beispiele.
#![allow(dead_code)]

use image::{GrayImage, Luma, Rgb, RgbImage};
use qrcode::{Color, EcLevel, QrCode};

/// Reale Länge: zwei Adressen, DNS, PSK, Name als Endpoint.
pub const CONF: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 10.8.0.2/32, fd42:42:42::2/128\nDNS = 10.8.0.1, fd42:42:42::1\nMTU = 1420\n\n[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nPresharedKey = /UwcSPg38hW/D9Y3tcS1FOV0K1wuURMbS0sesJEP5ak=\nEndpoint = mein-anschluss.dyndns.example.org:51820\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 25\n";

/// Kurze Konfiguration, wie sie Router ausgeben: ohne IPv6 und ohne PSK.
pub const CONF_SHORT: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 192.168.2.3/32\nDNS = 192.168.2.1\n\n[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nAllowedIPs = 0.0.0.0/0\nEndpoint = mein-anschluss.example.org:51820\n";

pub fn code(text: &str, module: u32, quiet: u32) -> GrayImage {
    let qr = QrCode::with_error_correction_level(text, EcLevel::L).unwrap();
    let n = qr.width() as u32;
    let colors = qr.to_colors();
    GrayImage::from_fn((n + 2 * quiet) * module, (n + 2 * quiet) * module, |x, y| {
        let (mx, my) = (x / module, y / module);
        let inside = (quiet..quiet + n).contains(&mx) && (quiet..quiet + n).contains(&my);
        Luma([if inside && colors[((my - quiet) * n + mx - quiet) as usize] == Color::Dark { 0 } else { 255 }])
    })
}

/// Abstand zum Rand eines abgerundeten Quadrats um den Ursprung (negativ = innen).
fn rounded(x: f32, y: f32, half: f32, radius: f32) -> f32 {
    let (qx, qy) = (x.abs() - half + radius, y.abs() - half + radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// Gestalteter Code, wie ihn Router-Oberflächen anzeigen: hellblau auf Weiß, ineinanderfließende runde Module,
/// abgerundete Suchmuster mit schmalem Spalt und ein Logo in der Mitte.
pub fn fancy_code(text: &str, module: u32, quiet: u32) -> RgbImage {
    let qr = QrCode::with_error_correction_level(text, EcLevel::Q).unwrap();
    let n = qr.width() as i32;
    let colors = qr.to_colors();
    let dark = |x: i32, y: i32| (0..n).contains(&x) && (0..n).contains(&y) && colors[(y * n + x) as usize] == Color::Dark;
    let (blue, white) = (Rgb([106, 171, 255]), Rgb([255, 255, 255]));
    let size = (n as u32 + 2 * quiet) * module;
    let finders = [(3.5, 3.5), (n as f32 - 3.5, 3.5), (3.5, n as f32 - 3.5)];
    RgbImage::from_fn(size, size, |px, py| {
        // Koordinaten in Modulen, Mitte des Bildpunkts
        let (fx, fy) = ((px as f32 + 0.5) / module as f32 - quiet as f32, (py as f32 + 0.5) / module as f32 - quiet as f32);
        for (cx, cy) in finders {
            let (x, y) = (fx - cx, fy - cy);
            if x.abs() <= 4.0 && y.abs() <= 4.0 {
                // Verhältnis 1:1:3:1:1 wie in der Norm, nur mit runden Ecken
                let ring = rounded(x, y, 3.5, 1.6) <= 0.0 && rounded(x, y, 2.5, 1.0) > 0.0;
                return if ring || rounded(x, y, 1.5, 0.7) <= 0.0 { blue } else { white };
            }
        }
        let (lx, ly) = (fx - n as f32 / 2.0, fy - n as f32 / 2.0);
        let logo = lx.hypot(ly);
        if logo <= n as f32 * 0.13 {
            let glyph = rounded(lx, ly, n as f32 * 0.055, n as f32 * 0.02) <= 0.0 && !(lx.abs() < n as f32 * 0.02 && ly < 0.0);
            return if glyph { blue } else { white };
        }
        let (mx, my) = (fx.floor() as i32, fy.floor() as i32);
        if !dark(mx, my) {
            return white;
        }
        let (u, v) = (fx - mx as f32 - 0.5, fy - my as f32 - 0.5);
        let neighbours = [dark(mx - 1, my), dark(mx + 1, my), dark(mx, my - 1), dark(mx, my + 1)];
        let toward = (u < 0.0 && neighbours[0]) || (u > 0.0 && neighbours[1]) || (v < 0.0 && neighbours[2]) || (v > 0.0 && neighbours[3]);
        let radius = if neighbours.contains(&true) { 0.5 } else { 0.4 };
        if toward || u.hypot(v) <= radius { blue } else { white }
    })
}

pub struct Rng(pub u32);
#[allow(clippy::should_implement_trait)]
impl Rng {
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }
}

/// Legt `src` perspektivisch in ein Bild mit unruhigem Hintergrund und Helligkeitsverlauf.
/// `map` bildet Zielkoordinaten (relativ zur Bildmitte) auf Quellkoordinaten (relativ zur Mitte) ab.
pub fn scene(src: &GrayImage, w: u32, h: u32, map: [f32; 9], noise: f32, dark: f32) -> GrayImage {
    let mut rng = Rng(0x1234_5678);
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    GrayImage::from_fn(w, h, |x, y| {
        let (dx, dy) = (x as f32 - w as f32 / 2.0, y as f32 - h as f32 / 2.0);
        let d = map[6] * dx + map[7] * dy + map[8];
        let u = (map[0] * dx + map[1] * dy + map[2]) / d + sw / 2.0;
        let v = (map[3] * dx + map[4] * dy + map[5]) / d + sh / 2.0;
        let value = if u >= 0.0 && v >= 0.0 && u < sw - 1.0 && v < sh - 1.0 {
            let (fu, fv) = (u.fract(), v.fract());
            let p = |x: u32, y: u32| f32::from(src.get_pixel(x, y).0[0]);
            let (x0, y0) = (u as u32, v as u32);
            let top = p(x0, y0) * (1.0 - fu) + p(x0 + 1, y0) * fu;
            let bottom = p(x0, y0 + 1) * (1.0 - fu) + p(x0 + 1, y0 + 1) * fu;
            30.0 + (top * (1.0 - fv) + bottom * fv) * 0.75
        } else {
            120.0 + 40.0 * ((x / 37 + y / 53) % 3) as f32 - 40.0
        };
        let light = dark + (1.0 - dark) * x as f32 / w as f32;
        Luma([(value * light + (rng.next() - 0.5) * noise).clamp(0.0, 255.0) as u8])
    })
}

/// Drehung um `degrees` mit Vergrößerung `zoom`, dazu Perspektive `px`/`py`.
pub fn transform(degrees: f32, zoom: f32, px: f32, py: f32) -> [f32; 9] {
    let (s, c) = degrees.to_radians().sin_cos();
    [c / zoom, s / zoom, 0.0, -s / zoom, c / zoom, 0.0, px, py, 1.0]
}
