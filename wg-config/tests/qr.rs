//! QR-Dekodierung mit echten, künstlich verschlechterten Codes.

mod common;

use std::io::Cursor;

use common::*;
use image::{imageops, DynamicImage, GrayImage, ImageFormat, Luma, Rgb, Rgba, RgbaImage};
use wg_config::{decode_qr_image, decode_qr_luma, parse_conf, QrError};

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
    assert!(live * 100 >= TOTAL * 90 && still * 100 >= TOTAL * 95);
}

/// Gestaltete Codes, wie sie Router-Oberflächen anzeigen: farbig mit wenig Kontrast, runde Module, Logo.
#[test]
fn styled_codes() {
    let blue = fancy_code(CONF_SHORT, 12, 4);
    for (name, img) in [
        ("groß", blue.clone()),
        // Bildschirmfoto: rund 4 Bildpunkte je Modul
        ("klein", imageops::resize(&blue, 324, 324, imageops::FilterType::Triangle)),
        ("lang", fancy_code(CONF, 6, 4)),
        // Gelb auf Weiß: in der Helligkeit fast unsichtbar
        ("gelb", {
            let mut yellow = blue.clone();
            yellow.pixels_mut().filter(|p| p.0[2] == 255 && p.0[0] < 255).for_each(|p| *p = Rgb([255, 212, 0]));
            yellow
        }),
    ] {
        let want = if name == "lang" { CONF } else { CONF_SHORT };
        assert_eq!(decode_qr_image(&encode(img, ImageFormat::Png)).as_deref(), Ok(want), "{name}");
    }

    // Vom Bildschirm abgefilmt: die Kamera liefert nur die Helligkeit.
    const TOTAL: usize = 40;
    let qr = imageops::grayscale(&blue);
    let mut rng = Rng(4711);
    let mut live = 0;
    for k in 0..TOTAL {
        let mut r = || {
            rng.next();
            rng.next();
            rng.next()
        };
        // Code 285 bis 430 Bildpunkte breit
        let zoom = (0.55 + r() * 0.27) * 520.0 / qr.width() as f32;
        let map = transform(r() * 360.0, zoom, (r() - 0.5) * 0.0006, (r() - 0.5) * 0.0006);
        let noise = r() * [5.0, 30.0, 60.0][k % 3];
        let img = imageops::blur(&scene(&qr, 1280, 720, map, noise, 0.3 + 0.7 * r()), 0.3 + r() * 1.5);
        live += usize::from(decode_qr_luma(1280, 720, 1280, img.as_raw()).as_deref() == Some(CONF_SHORT));
    }
    eprintln!("gestaltet, Kamerabild {live}/{TOTAL}");
    assert!(live * 100 >= TOTAL * 50);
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
