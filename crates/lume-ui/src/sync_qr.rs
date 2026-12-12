use iced::widget::image;
use qrcode::{Color as QrColor, EcLevel, QrCode};

/// Renders a high-contrast RGBA QR code bitmap with a 4-module white quiet zone
/// suitable for instant iPhone camera scanning over dark glass backgrounds.
pub fn render_sync_qr_rgba(payload: &str, min_size_px: u32) -> Option<(u32, u32, Vec<u8>)> {
    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M).ok()?;
    let modules = code.width() as u32;
    let quiet = 4u32;
    let total_modules = modules + quiet * 2;
    let scale = (min_size_px / total_modules).max(4);
    let dim = total_modules * scale;

    let mut rgba = vec![255u8; (dim * dim * 4) as usize];
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx as usize, my as usize)] == QrColor::Dark {
                let start_x = (mx + quiet) * scale;
                let start_y = (my + quiet) * scale;
                for dy in 0..scale {
                    let row = (start_y + dy) * dim;
                    for dx in 0..scale {
                        let idx = ((row + start_x + dx) * 4) as usize;
                        rgba[idx] = 16;
                        rgba[idx + 1] = 18;
                        rgba[idx + 2] = 24;
                        rgba[idx + 3] = 255;
                    }
                }
            }
        }
    }

    Some((dim, dim, rgba))
}

pub fn render_sync_qr_handle(payload: &str) -> Option<image::Handle> {
    let (w, h, pixels) = render_sync_qr_rgba(payload, 220)?;
    Some(image::Handle::from_rgba(w, h, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_non_empty_square_qr_bitmap_with_dark_and_light_pixels() {
        let (w, h, rgba) = render_sync_qr_rgba("lume-sync-v1:test.payload", 200).unwrap();
        assert_eq!(w, h);
        assert!(w >= 160);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let has_dark = rgba.as_chunks::<4>().0.iter().any(|px| px[0] < 32);
        let has_light = rgba.as_chunks::<4>().0.iter().any(|px| px[0] > 240);
        assert!(has_dark && has_light);
    }
}
