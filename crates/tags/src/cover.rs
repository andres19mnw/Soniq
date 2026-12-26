//! Procesamiento de portadas: recorte cuadrado centrado y JPEG calidad 95.

use image::codecs::jpeg::JpegEncoder;
use image::GenericImageView;

use crate::{Result, TagError};

/// Calidad de compresión JPEG exigida por el contrato.
pub const COVER_JPEG_QUALITY: u8 = 95;

/// Confianza mínima para considerar la portada de un candidato.
pub const COVER_MIN_CONFIDENCE: f64 = 0.80;

/// Recorta la imagen al cuadrado centrado más grande posible y la codifica
/// como JPEG con la calidad indicada.
pub fn square_cover_jpeg(bytes: &[u8], quality: u8) -> Result<Vec<u8>> {
    let image = image::load_from_memory(bytes)?;
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Err(TagError::Image(image::ImageError::Parameter(
            image::error::ParameterError::from_kind(
                image::error::ParameterErrorKind::DimensionMismatch,
            ),
        )));
    }
    let side = width.min(height);
    let x = (width - side) / 2;
    let y = (height - side) / 2;
    let cropped = image.crop_imm(x, y, side, side);
    let rgb = cropped.to_rgb8();

    let mut output = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut output, quality);
    encoder.encode_image(&rgb)?;
    Ok(output)
}

/// Recorte cuadrado centrado + JPEG calidad 95 (valores por defecto de Soniq).
pub fn normalize_cover(bytes: &[u8]) -> Result<Vec<u8>> {
    square_cover_jpeg(bytes, COVER_JPEG_QUALITY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb, RgbImage};

    fn solid_image(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
        let image: RgbImage = ImageBuffer::from_pixel(width, height, Rgb(color));
        let mut bytes = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn solid_jpeg(width: u32, height: u32) -> Vec<u8> {
        let image: RgbImage = ImageBuffer::from_pixel(width, height, Rgb([10, 120, 200]));
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 90);
        encoder.encode_image(&image).unwrap();
        bytes
    }

    #[test]
    fn center_crops_landscape_and_portrait() {
        for (width, height) in [(1200, 800), (800, 1200), (600, 600)] {
            let png = solid_image(width, height, [200, 30, 40]);
            let jpeg = normalize_cover(&png).unwrap();
            assert!(jpeg.starts_with(&[0xFF, 0xD8]), "cabecera JPEG");
            let decoded = image::load_from_memory(&jpeg).unwrap();
            let expected = width.min(height);
            assert_eq!(decoded.width(), expected);
            assert_eq!(decoded.height(), expected);
        }
    }

    #[test]
    fn converts_png_to_jpeg_q95() {
        let png = solid_image(800, 1200, [10, 20, 30]);
        let jpeg = normalize_cover(&png).unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(!jpeg.starts_with(&[0x89, b'P', b'N', b'G']));
        assert_ne!(jpeg, png);
    }

    #[test]
    fn accepts_jpeg_input() {
        let jpeg_in = solid_jpeg(1600, 900);
        let jpeg_out = normalize_cover(&jpeg_in).unwrap();
        let decoded = image::load_from_memory(&jpeg_out).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (900, 900));
    }

    #[test]
    fn rejects_invalid_image() {
        assert!(normalize_cover(b"not an image").is_err());
    }
}
