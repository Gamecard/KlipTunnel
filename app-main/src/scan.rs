//! Dekodiert Kamerabilder in einem eigenen Thread und liefert die Vorschau.

use std::sync::{mpsc, Arc};

use core_types::{FrameSlot, VideoFrame};
use tokio::sync::watch;

use crate::{engine::Repaint, platform::CameraFrame};

/// Längste Kante der Vorschau in Pixeln
const PREVIEW_EDGE: usize = 640;

pub struct DecoderSink(mpsc::SyncSender<CameraFrame>);

impl DecoderSink {
    /// Verwirft das Bild, wenn das vorige noch in Arbeit ist.
    pub fn offer(&self, frame: CameraFrame) {
        let _ = self.0.try_send(frame);
    }
}

/// Der Thread endet, sobald die Senke verworfen wird.
pub fn spawn_decoder(preview: watch::Sender<FrameSlot>, repaint: Repaint, on_text: impl Fn(String) + Send + 'static) -> DecoderSink {
    let (tx, rx) = mpsc::sync_channel::<CameraFrame>(1);
    let spawned = std::thread::Builder::new().name("qr-scan".into()).spawn(move || {
        let mut seq = 0;
        while let Ok(frame) = rx.recv() {
            if frame.width == 0 || frame.height == 0 || frame.data.len() < frame.width * frame.height {
                continue;
            }
            seq += 1;
            preview.send_replace(Some(Arc::new(preview_frame(&frame, seq))));
            repaint();
            if let Some(text) = wg_config::decode_qr_luma(frame.width, frame.height, frame.width, &frame.data) {
                on_text(text);
            }
        }
        preview.send_replace(None);
    });
    if let Err(e) = spawned {
        log::error!("Scan-Thread konnte nicht gestartet werden: {e}");
    }
    DecoderSink(tx)
}

/// Verkleinert und dreht das Sensorbild in die Anzeigelage.
fn preview_frame(frame: &CameraFrame, seq: u64) -> VideoFrame {
    let step = frame.width.max(frame.height).div_ceil(PREVIEW_EDGE).max(1);
    let (w, h) = ((frame.width / step).max(1), (frame.height / step).max(1));
    let (out_w, out_h) = if frame.rotation_degrees % 180 == 90 { (h, w) } else { (w, h) };
    let mut data = Vec::with_capacity(out_w * out_h * 4);
    for y in 0..out_h {
        for x in 0..out_w {
            let (sx, sy) = match frame.rotation_degrees % 360 {
                90 => (y, h - 1 - x),
                180 => (w - 1 - x, h - 1 - y),
                270 => (w - 1 - y, x),
                _ => (x, y),
            };
            let v = frame.data[sy * step * frame.width + sx * step];
            data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    VideoFrame { width: out_w as u32, height: out_h as u32, data, seq }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation() {
        // 1 2 3
        // 4 5 6
        let frame = |rotation_degrees| CameraFrame { width: 3, height: 2, data: vec![1, 2, 3, 4, 5, 6], rotation_degrees };
        let gray = |r| {
            let f = preview_frame(&frame(r), 1);
            assert_eq!(f.data.len(), (f.width * f.height * 4) as usize);
            (f.width, f.height, f.data.chunks(4).map(|c| c[0]).collect::<Vec<_>>())
        };
        assert_eq!(gray(0), (3, 2, vec![1, 2, 3, 4, 5, 6]));
        assert_eq!(gray(90), (2, 3, vec![4, 1, 5, 2, 6, 3]));
        assert_eq!(gray(180), (3, 2, vec![6, 5, 4, 3, 2, 1]));
        assert_eq!(gray(270), (2, 3, vec![3, 6, 2, 5, 1, 4]));
    }
}
