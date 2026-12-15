//! Kamerabild: ein einmal berechneter Bildzyklus mit fahrender Düse.

use std::{io::Cursor, sync::Arc, time::Duration};

use http_body_util::BodyExt;
use hyper::{body::Bytes, header, Response};
use image::{codecs::jpeg::JpegEncoder, Rgb, RgbImage};
use tokio::{sync::mpsc, time::interval};

use super::{reply, ChannelBody, Printer, ReplyBody};

const FRAMES: u32 = 45;

pub async fn render(size: (u32, u32)) -> Arc<Vec<Bytes>> {
    let images = tokio::task::spawn_blocking(move || (0..FRAMES).map(|n| frame(size, n)).collect());
    Arc::new(images.await.expect("Bilder berechnet"))
}

fn frame((w, h): (u32, u32), n: u32) -> Bytes {
    let phase = f64::from(n) / f64::from(FRAMES);
    let angle = phase * std::f64::consts::TAU;
    let (wf, hf) = (f64::from(w), f64::from(h));
    let (nozzle_x, nozzle_y) = (wf * (0.5 + 0.28 * angle.cos()), hf * (0.45 + 0.08 * angle.sin()));
    let mut image = RgbImage::from_fn(w, h, |x, y| {
        let (x, y) = (f64::from(x), f64::from(y));
        let bed = y > hf * 0.78;
        let part = (x - wf * 0.5).abs() < wf * 0.18 && y > hf * 0.55 && y <= hf * 0.78;
        let gantry = (y - (nozzle_y - hf * 0.12)).abs() < hf * 0.02;
        let head = (x - nozzle_x).abs() < wf * 0.05 && (y - nozzle_y + hf * 0.08).abs() < hf * 0.08;
        let tip = y > nozzle_y && y < nozzle_y + hf * 0.05 && (x - nozzle_x).abs() < (nozzle_y + hf * 0.05 - y) * 0.5;
        if tip {
            Rgb([230, 180, 60])
        } else if head {
            Rgb([210, 60, 50])
        } else if gantry {
            Rgb([150, 155, 165])
        } else if part {
            // Schichtlinien
            if (y as u32 / 6).is_multiple_of(2) { Rgb([60, 150, 220]) } else { Rgb([45, 120, 190]) }
        } else if bed {
            if (x as u32 / 40 + y as u32 / 20).is_multiple_of(2) { Rgb([70, 70, 74]) } else { Rgb([58, 58, 62]) }
        } else {
            let shade = (28.0 + 40.0 * y / hf) as u8;
            Rgb([shade, shade, shade + 10])
        }
    });
    // Laufbalken oben zeigt, ob Bilder ankommen und in der richtigen Reihenfolge sind.
    for x in 0..(wf * phase) as u32 {
        for y in 0..(h / 60).max(1) {
            image.put_pixel(x.min(w - 1), y, Rgb([90, 220, 120]));
        }
    }
    let mut out = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut out, 80).encode_image(&image).expect("JPEG kodiert");
    out.into_inner().into()
}

pub fn respond(printer: &Arc<Printer>, action: &str) -> Response<ReplyBody> {
    let images = printer.images.clone();
    let period = Duration::from_secs(1) / printer.options.webcam_fps.max(1);
    let index = (printer.uptime() / period.as_secs_f64()) as usize;
    if action == "snapshot" {
        return reply(200, "image/jpeg", images[index % images.len()].clone());
    }
    let (tx, rx) = mpsc::channel(2);
    tokio::spawn(async move {
        let mut tick = interval(period);
        for image in images.iter().cycle().skip(index % images.len()) {
            tick.tick().await;
            let head = format!("--boundarydonotcross\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", image.len());
            let part = [head.as_bytes(), image, b"\r\n"].concat();
            if tx.send(part.into()).await.is_err() {
                return;
            }
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "multipart/x-mixed-replace;boundary=boundarydonotcross")
        .header(header::CACHE_CONTROL, "no-store")
        .body(ChannelBody(rx).boxed_unsync())
        .expect("gültige Antwort")
}
