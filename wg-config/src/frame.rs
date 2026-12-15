//! Helligkeitsbild der Kamera und die davon unabhängig testbare Rechenarbeit.

/// Kamerabild, nur Helligkeit, dicht gepackt: `data.len() == width * height`.
#[derive(Clone, PartialEq, Eq)]
pub struct LumaFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    /// Um so viel muss das Bild im Uhrzeigersinn gedreht werden, damit es in der
    /// natürlichen Gerätehaltung aufrecht steht (0, 90, 180 oder 270).
    pub rotation_degrees: u16,
}

impl LumaFrame {
    /// Sucht in diesem Bild nach einem QR-Code.
    pub fn decode_qr(&self) -> Option<String> {
        let (w, h) = (self.width as usize, self.height as usize);
        crate::decode_qr_luma(w, h, w, &self.data)
    }
}

impl std::fmt::Debug for LumaFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LumaFrame({}x{}, {}°)", self.width, self.height, self.rotation_degrees)
    }
}

/// Kopiert eine Bildebene dicht gepackt. `None`, wenn die Angaben nicht zum Puffer passen.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn pack_plane(
    width: usize,
    height: usize,
    row_stride: usize,
    pixel_stride: usize,
    data: &[u8],
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || pixel_stride == 0 {
        return None;
    }
    // Die letzte Zeile darf kürzer als row_stride sein.
    let row_len = (width - 1).checked_mul(pixel_stride)?.checked_add(1)?;
    let needed = (height - 1).checked_mul(row_stride)?.checked_add(row_len)?;
    if row_stride < row_len || data.len() < needed {
        return None;
    }
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        let row = &data[y * row_stride..][..row_len];
        if pixel_stride == 1 {
            out.extend_from_slice(row);
        } else {
            out.extend(row.iter().step_by(pixel_stride));
        }
    }
    Some(out)
}

/// Größe nahe 1920×1080: dichte Codes auf einem Monitor haben aus bequemem Abstand sonst nur zwei bis drei
/// Bildpunkte je Modul. Mehr Auflösung bringt wenig und kostet je Bild spürbar Rechenzeit.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn choose_size(sizes: &[(i32, i32)]) -> Option<(i32, i32)> {
    const TARGET: f64 = 1920.0 * 1080.0;
    sizes.iter().copied().filter(|(w, h)| *w > 0 && *h > 0).min_by(|a, b| {
        let distance = |(w, h): &(i32, i32)| (f64::from(*w) * f64::from(*h) / TARGET).ln().abs();
        distance(a).total_cmp(&distance(b))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing() {
        assert_eq!(pack_plane(2, 2, 4, 1, &[1, 2, 9, 9, 3, 4]).unwrap(), [1, 2, 3, 4]);
        assert_eq!(pack_plane(2, 2, 4, 2, &[1, 9, 2, 9, 3, 9, 4]).unwrap(), [1, 2, 3, 4]);
        assert_eq!(pack_plane(2, 2, 4, 1, &[1, 2, 9, 9, 3]), None);
        assert_eq!(pack_plane(4, 1, 2, 1, &[0; 8]), None);
        assert_eq!(pack_plane(0, 1, 2, 1, &[0; 8]), None);
        assert_eq!(pack_plane(usize::MAX, usize::MAX, usize::MAX, 2, &[0; 8]), None);
    }

    #[test]
    fn size_choice() {
        assert_eq!(choose_size(&[(4000, 3000), (1920, 1080), (1280, 720), (640, 480)]), Some((1920, 1080)));
        assert_eq!(choose_size(&[(4000, 3000), (2560, 1440), (1280, 720), (640, 480)]), Some((2560, 1440)));
        assert_eq!(choose_size(&[(4000, 3000), (1280, 960), (640, 480)]), Some((1280, 960)));
        assert_eq!(choose_size(&[(640, 480), (320, 240)]), Some((640, 480)));
        assert_eq!(choose_size(&[(0, 5)]), None);
    }
}
