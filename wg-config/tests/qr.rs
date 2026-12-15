//! QR-Dekodierung mit echten, künstlich verschlechterten Codes.

use std::io::Cursor;

use image::{imageops, DynamicImage, GrayImage, ImageFormat, Luma, Rgba, RgbaImage};
use qrcode::{Color, EcLevel, QrCode};
use wg_config::{decode_qr_image, decode_qr_luma, parse_conf, QrError};

/// Reale Länge: zwei Adressen, DNS, PSK, Name als Endpoint.
const CONF: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 10.8.0.2/32, fd42:42:42::2/128\nDNS = 10.8.0.1, fd42:42:42::1\nMTU = 1420\n\n[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nPresharedKey = /UwcSPg38hW/D9Y3tcS1FOV0K1wuURMbS0sesJEP5ak=\nEndpoint = mein-anschluss.dyndns.example.org:51820\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 25\n";

fn code(text: &str, module: u32, quiet: u32) -> GrayImage {
    let qr = QrCode::with_error_correction_level(text, EcLevel::L).unwrap();
    let n = qr.width() as u32;
    let colors = qr.to_colors();
    GrayImage::from_fn((n + 2 * quiet) * module, (n + 2 * quiet) * module, |x, y| {
        let (mx, my) = (x / module, y / module);
        let inside = (quiet..quiet + n).contains(&mx) && (quiet..quiet + n).contains(&my);
        Luma([if inside && colors[((my - quiet) * n + mx - quiet) as usize] == Color::Dark { 0 } else { 255 }])
    })
}

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }
}

/// Legt `src` perspektivisch in ein Bild mit unruhigem Hintergrund und Helligkeitsverlauf.
/// `h` bildet Zielkoordinaten (relativ zur Bildmitte) auf Quellkoordinaten (relativ zur Mitte) ab.
fn scene(src: &GrayImage, w: u32, h: u32, map: [f32; 9], noise: f32, dark: f32) -> GrayImage {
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
fn transform(degrees: f32, zoom: f32, px: f32, py: f32) -> [f32; 9] {
    let (s, c) = degrees.to_radians().sin_cos();
    [c / zoom, s / zoom, 0.0, -s / zoom, c / zoom, 0.0, px, py, 1.0]
}

fn encode(img: impl Into<DynamicImage>, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    img.into().write_to(&mut out, format).unwrap();
    out.into_inner()
}

#[track_caller]
fn expect_image(img: &GrayImage, format: ImageFormat) {
    let text = decode_qr_image(&encode(img.clone(), format)).expect("QR-Code nicht gefunden");
    assert_eq!(text, CONF);
}

#[test]
fn clean_codes_all_sizes_and_borders() {
    assert_eq!(parse_conf("x", CONF).unwrap().peers.len(), 1);
    for module in [1, 2, 3, 5, 10, 25] {
        for quiet in [0, 1, 4] {
            let text = decode_qr_image(&encode(code(CONF, module, quiet), ImageFormat::Png));
            assert_eq!(text.as_deref(), Ok(CONF), "Modul {module}, Rand {quiet}");
        }
    }
}

#[test]
fn inverted_and_transparent() {
    let mut inverted = code(CONF, 6, 4);
    imageops::invert(&mut inverted);
    expect_image(&inverted, ImageFormat::Png);

    // Dunkles Design: heller Code auf dunkelgrauem Bildschirm
    let mut screen = GrayImage::from_pixel(1080, 2400, Luma([18]));
    let mut qr = code(CONF, 8, 0);
    for p in qr.pixels_mut() {
        p.0[0] = if p.0[0] == 0 { 230 } else { 18 };
    }
    imageops::overlay(&mut screen, &qr, 200, 700);
    expect_image(&screen, ImageFormat::Png);

    for ink in [0u8, 255] {
        let qr = code(CONF, 5, 2);
        let rgba = RgbaImage::from_fn(qr.width(), qr.height(), |x, y| {
            if qr.get_pixel(x, y).0[0] == 0 { Rgba([ink, ink, ink, 255]) } else { Rgba([0, 0, 0, 0]) }
        });
        assert_eq!(decode_qr_image(&encode(rgba, ImageFormat::Png)).as_deref(), Ok(CONF), "Farbe {ink}");
    }
}

#[test]
fn rotations() {
    let qr = code(CONF, 6, 4);
    for rotated in [imageops::rotate90(&qr), imageops::rotate180(&qr), imageops::rotate270(&qr)] {
        expect_image(&rotated, ImageFormat::Png);
    }
    for degrees in [7.0, 20.0, 45.0, 73.0, 133.0, 200.0, 305.0] {
        let img = scene(&qr, 1280, 960, transform(degrees, 1.3, 0.0, 0.0), 10.0, 0.7);
        let text = decode_qr_image(&encode(img, ImageFormat::Png));
        assert_eq!(text.as_deref(), Ok(CONF), "{degrees}°");
    }
}

#[test]
fn blur_noise_and_perspective() {
    let qr = code(CONF, 8, 4);
    for (i, (map, noise, dark, blur)) in [
        (transform(4.0, 1.0, 0.0, 0.0), 40.0, 0.5, 1.5),
        (transform(-10.0, 1.0, 0.00015, 0.0), 25.0, 0.6, 1.0),
        (transform(12.0, 1.1, 0.0002, 0.0002), 15.0, 0.6, 0.8),
        (transform(90.0, 1.0, 0.0, 0.0003), 15.0, 0.5, 0.8),
    ]
    .into_iter()
    .enumerate()
    {
        let img = imageops::blur(&scene(&qr, 1600, 1200, map, noise, dark), blur);
        let text = decode_qr_image(&encode(img, ImageFormat::Jpeg));
        assert_eq!(text.as_deref(), Ok(CONF), "Fall {i}");
    }
}

#[test]
fn twelve_megapixel_photo() {
    let qr = code(CONF, 8, 4);
    // Formatfüllend und klein im Bild
    for zoom in [4.0, 1.0] {
        let img = scene(&qr, 4000, 3000, transform(15.0, zoom, 0.00003, 0.00005), 30.0, 0.5);
        let bytes = encode(imageops::blur(&img, 1.0), ImageFormat::Jpeg);
        let start = std::time::Instant::now();
        assert_eq!(decode_qr_image(&bytes).as_deref(), Ok(CONF), "Vergrößerung {zoom}");
        eprintln!("12 MP, Vergrößerung {zoom}: {:?}", start.elapsed());
    }
    let empty = encode(GrayImage::from_fn(4000, 3000, |x, y| Luma([((x * 7) ^ (y * 13)) as u8])), ImageFormat::Jpeg);
    let start = std::time::Instant::now();
    assert_eq!(decode_qr_image(&empty), Err(QrError::NotFound));
    eprintln!("12 MP ohne Code: {:?}", start.elapsed());
}

#[test]
fn prefers_wireguard_among_several_codes() {
    let mut img = GrayImage::from_pixel(1500, 900, Luma([255]));
    imageops::overlay(&mut img, &code("https://example.org", 8, 4), 20, 20);
    imageops::overlay(&mut img, &code(CONF, 8, 4), 700, 100);
    expect_image(&img, ImageFormat::Png);
}

#[test]
fn luma_with_stride() {
    let qr = code(CONF, 8, 4);
    for invert in [0u8, 255] {
        let img = scene(&qr, 1280, 720, transform(90.0, 1.0, 0.0001, 0.0), 12.0, 0.6);
        let stride = 1344;
        let mut plane: Vec<u8> = Vec::new();
        for row in img.rows().map(|r| r.map(|p| p.0[0])) {
            plane.extend(row.map(|v| v ^ invert));
            plane.extend((1280..stride).map(|i| (i * 31) as u8));
        }
        // Kameras lassen den Rest der letzten Zeile weg.
        plane.truncate(stride * 719 + 1280);
        let start = std::time::Instant::now();
        assert_eq!(decode_qr_luma(1280, 720, stride, &plane).as_deref(), Some(CONF));
        eprintln!("Kamerabild: {:?}", start.elapsed());
        plane.pop();
        assert_eq!(decode_qr_luma(1280, 720, stride, &plane), None);
    }
    for (w, h, s, len) in [(0, 0, 0, 0), (5, 5, 5, 25), (100, 100, 50, 10_000), (usize::MAX, 2, usize::MAX, 10)] {
        assert_eq!(decode_qr_luma(w, h, s, &vec![0; len]), None);
    }
    let start = std::time::Instant::now();
    let noise: Vec<u8> = { let mut r = Rng(7); (0..1280 * 720).map(|_| (r.next() * 255.0) as u8).collect() };
    assert_eq!(decode_qr_luma(1280, 720, 1280, &noise), None);
    eprintln!("Kamerabild nur Rauschen: {:?}", start.elapsed());
}

#[test]
fn bad_input() {
    assert_eq!(decode_qr_image(b""), Err(QrError::UnsupportedFormat));
    assert_eq!(decode_qr_image(b"[Interface]"), Err(QrError::UnsupportedFormat));
    assert_eq!(decode_qr_image(b"RIFF\x10\0\0\0WEBPVP8 "), Err(QrError::UnsupportedFormat));
    let png = encode(code(CONF, 4, 4), ImageFormat::Png);
    assert_eq!(decode_qr_image(&png[..png.len() / 2]), Err(QrError::Damaged));

    // PNG-Kopf mit 29999×29999 Punkten: muss abgelehnt werden, ohne den Speicher anzulegen.
    let mut bomb = png.clone();
    bomb[16..20].copy_from_slice(&29_999u32.to_be_bytes());
    bomb[20..24].copy_from_slice(&29_999u32.to_be_bytes());
    let crc = crc32(&bomb[12..29]);
    bomb[29..33].copy_from_slice(&crc.to_be_bytes());
    assert_eq!(decode_qr_image(&bomb), Err(QrError::TooLarge));

    // Beliebig verfälschte Bilder dürfen weder Panik noch Hänger auslösen.
    let jpg = encode(code(CONF, 4, 4), ImageFormat::Jpeg);
    let mut rng = Rng(99);
    for source in [&png, &jpg] {
        for _ in 0..60 {
            let mut broken = source.to_vec();
            for _ in 0..8 {
                let i = (rng.next() * (broken.len() - 1) as f32) as usize;
                broken[i] = (rng.next() * 255.0) as u8;
            }
            let _ = decode_qr_image(&broken);
        }
    }
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |mut crc, b| {
        crc ^= u32::from(*b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
        crc
    })
}

/// Zufällige Lagen, Perspektiven, Schärfen und Beleuchtungen bei nur 4,4 bis 6,5 Pixeln je Modul.
#[test]
fn random_scenes() {
    const TOTAL: usize = 40;
    let qr = code(CONF, 8, 4);
    let mut rng = Rng(4711);
    let (mut live, mut still) = (0, 0);
    for k in 0..TOTAL {
        let mut r = || {
            // xorshift: aufeinanderfolgende Werte hängen sichtbar zusammen
            rng.next();
            rng.next();
            rng.next()
        };
        let map = transform(r() * 360.0, 0.55 + r() * 0.27, (r() - 0.5) * 0.0006, (r() - 0.5) * 0.0006);
        let noise = r() * [5.0, 30.0, 60.0][k % 3];
        let img = scene(&qr, 1280, 720, map, noise, 0.3 + 0.7 * r());
        let img = imageops::blur(&img, 0.3 + r() * 1.5);
        live += usize::from(decode_qr_luma(1280, 720, 1280, img.as_raw()).as_deref() == Some(CONF));
        still += usize::from(decode_qr_image(&encode(img, ImageFormat::Jpeg)).as_deref() == Ok(CONF));
    }
    eprintln!("Kamerabild {live}/{TOTAL}, Standbild {still}/{TOTAL}");
    // Beim Live-Scan folgt sofort das nächste Bild, beim Standbild gibt es nur einen Versuch.
    assert!(live * 100 >= TOTAL * 75 && still * 100 >= TOTAL * 95);
}

/// `QR_BILDER=<Ordner>`: fremde Bilder prüfen, deren Inhalt als `wg.conf` daneben liegt.
#[test]
fn external_images() {
    let Some(dir) = std::env::var_os("QR_BILDER") else { return };
    let want = std::fs::read_to_string(std::path::Path::new(&dir).join("wg.conf")).unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "png" || e == "jpg") {
            let start = std::time::Instant::now();
            let got = decode_qr_image(&std::fs::read(&path).unwrap());
            eprintln!("{}: {:?}", path.display(), start.elapsed());
            assert_eq!(got.as_deref(), Ok(want.as_str()), "{}", path.display());
        }
    }
}
