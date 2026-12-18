use std::io::Cursor;

use crate::error::{Result, VisionError};

pub(crate) const MAX_IMAGE_DIM: u32 = 8192;

/// Contiguous straight-alpha RGBA8 image buffer (100% safe Rust).
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaImage {
    /// Creates a new RGBA8 image after validating dimensions and byte length.
    ///
    /// # Errors
    /// Returns [`VisionError::InvalidImage`] on zero/oversized dimensions or length mismatch.
    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> Result<Self> {
        if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
            return Err(VisionError::InvalidImage(format!(
                "dimensions {width}x{height} out of bounds 1..={MAX_IMAGE_DIM}"
            )));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| VisionError::InvalidImage("image buffer size overflow".to_owned()))?;
        if data.len() != expected {
            return Err(VisionError::InvalidImage(format!(
                "RGBA buffer len {} != expected {expected}",
                data.len()
            )));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Creates a solid-color RGBA8 image.
    ///
    /// # Errors
    /// Returns [`VisionError::InvalidImage`] on invalid dimensions.
    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Result<Self> {
        if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
            return Err(VisionError::InvalidImage(format!(
                "dimensions {width}x{height} out of bounds 1..={MAX_IMAGE_DIM}"
            )));
        }
        let total = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| VisionError::InvalidImage("image buffer size overflow".to_owned()))?;
        let mut data = vec![0u8; total];
        for px in data.as_chunks_mut::<4>().0 {
            *px = rgba;
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Decodes any standard PNG (RGB, RGBA, Grayscale, Indexed) into straight-alpha RGBA8.
    ///
    /// # Errors
    /// Returns [`VisionError::PngDecode`] if PNG parsing fails or dimensions are unsupported.
    pub fn decode_png(bytes: &[u8]) -> Result<Self> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(
            png::Transformations::EXPAND
                | png::Transformations::STRIP_16
                | png::Transformations::ALPHA,
        );
        let mut reader = decoder
            .read_info()
            .map_err(|e| VisionError::PngDecode(e.to_string()))?;
        let info = reader.info();
        let w = info.width;
        let h = info.height;
        if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
            return Err(VisionError::PngDecode(format!(
                "PNG dimensions {w}x{h} outside allowed 1..={MAX_IMAGE_DIM}"
            )));
        }
        let out_size = reader
            .output_buffer_size()
            .ok_or_else(|| VisionError::PngDecode("PNG output buffer size overflow".to_owned()))?;
        let mut raw = vec![0u8; out_size];
        let frame = reader
            .next_frame(&mut raw)
            .map_err(|e| VisionError::PngDecode(e.to_string()))?;
        let slice = &raw[..frame.buffer_size()];

        let rgba = match frame.color_type {
            png::ColorType::Rgba => slice.to_vec(),
            png::ColorType::Rgb => {
                let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
                for px in slice.as_chunks::<3>().0 {
                    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                out
            }
            png::ColorType::GrayscaleAlpha => {
                let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
                for px in slice.as_chunks::<2>().0 {
                    out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
                for &g in slice {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            png::ColorType::Indexed => {
                return Err(VisionError::PngDecode(
                    "unexpected unexpanded indexed PNG".to_owned(),
                ));
            }
        };

        Self::from_rgba(w, h, rgba)
    }

    /// Decodes PNG, JPEG, WebP, or BMP image bytes into straight-alpha RGBA8.
    ///
    /// Tries [`Self::decode_png`] first so standard PNG inputs keep identical behavior, then falls
    /// back to `image::ImageReader` for JPEG/WebP/BMP clipboard pastes and screenshots.
    ///
    /// # Errors
    /// Returns [`VisionError::PngDecode`] if decoding fails or image dimensions exceed bounds.
    pub fn decode_any_image(bytes: &[u8]) -> Result<Self> {
        if let Ok(img) = Self::decode_png(bytes) {
            return Ok(img);
        }
        let mut reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| VisionError::PngDecode(format!("failed to detect image format: {e}")))?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_IMAGE_DIM);
        limits.max_image_height = Some(MAX_IMAGE_DIM);
        reader.limits(limits);
        let dyn_img = reader
            .decode()
            .map_err(|e| VisionError::PngDecode(format!("unsupported or corrupt image: {e}")))?;
        let rgba = dyn_img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
            return Err(VisionError::PngDecode(format!(
                "image dimensions {w}x{h} outside allowed 1..={MAX_IMAGE_DIM}"
            )));
        }
        Self::from_rgba(w, h, rgba.into_raw())
    }

    /// Encodes this RGBA8 buffer into PNG bytes.
    ///
    /// # Errors
    /// Returns [`VisionError::PngEncode`] on encoder failure.
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(self.data.len() / 2);
        {
            let mut enc = png::Encoder::new(&mut out, self.width, self.height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc
                .write_header()
                .map_err(|e| VisionError::PngEncode(e.to_string()))?;
            writer
                .write_image_data(&self.data)
                .map_err(|e| VisionError::PngEncode(e.to_string()))?;
        }
        Ok(out)
    }

    #[inline]
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.data[idx..idx + 4].copy_from_slice(&rgba);
    }

    /// Bilinear resize into `(dst_w, dst_h)` (pure safe Rust).
    #[must_use]
    pub fn resize_bilinear(&self, dst_w: u32, dst_h: u32) -> Self {
        let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        let scale_w = (self.width as f32) / (dst_w.max(1) as f32);
        let scale_h = (self.height as f32) / (dst_h.max(1) as f32);
        let max_x = self.width.saturating_sub(1);
        let max_y = self.height.saturating_sub(1);

        for dy in 0..dst_h {
            let fy = ((dy as f32) + 0.5) * scale_h - 0.5;
            let y0 = fy.floor().clamp(0.0, max_y as f32) as u32;
            let y1 = (y0 + 1).min(max_y);
            let wy = (fy - (y0 as f32)).clamp(0.0, 1.0);

            for dx in 0..dst_w {
                let fx = ((dx as f32) + 0.5) * scale_w - 0.5;
                let x0 = fx.floor().clamp(0.0, max_x as f32) as u32;
                let x1 = (x0 + 1).min(max_x);
                let wx = (fx - (x0 as f32)).clamp(0.0, 1.0);

                let p00 = self.pixel(x0, y0);
                let p10 = self.pixel(x1, y0);
                let p01 = self.pixel(x0, y1);
                let p11 = self.pixel(x1, y1);

                let idx = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                for c in 0..4 {
                    let top = f32::from(p00[c]) * (1.0 - wx) + f32::from(p10[c]) * wx;
                    let bot = f32::from(p01[c]) * (1.0 - wx) + f32::from(p11[c]) * wx;
                    let val = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0);
                    out[idx + c] = val as u8;
                }
            }
        }

        Self {
            width: dst_w,
            height: dst_h,
            data: out,
        }
    }

    /// Alpha-blends `src` onto `self` at `(dst_x, dst_y)` (useful for synthetic test fixtures).
    pub fn blit_over(&mut self, src: &Self, dst_x: u32, dst_y: u32) {
        for sy in 0..src.height {
            let ty = dst_y + sy;
            if ty >= self.height {
                break;
            }
            for sx in 0..src.width {
                let tx = dst_x + sx;
                if tx >= self.width {
                    break;
                }
                let sp = src.pixel(sx, sy);
                let a = f32::from(sp[3]) / 255.0;
                if a <= 0.0 {
                    continue;
                }
                let dp = self.pixel(tx, ty);
                let mut blended = [0u8; 4];
                for c in 0..3 {
                    blended[c] = (f32::from(sp[c]) * a + f32::from(dp[c]) * (1.0 - a))
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
                blended[3] = 255;
                self.set_pixel(tx, ty, blended);
            }
        }
    }
}

/// Perceived luminance in `[0.0, 255.0]`.
#[inline]
#[must_use]
pub fn pixel_luma(rgba: [u8; 4]) -> f32 {
    0.299 * f32::from(rgba[0]) + 0.587 * f32::from(rgba[1]) + 0.114 * f32::from(rgba[2])
}
