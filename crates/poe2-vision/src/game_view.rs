//! Resolution- and aspect-ratio-adaptive 1440p normalizer, RGBA cropping, and masked NCC for
//! Path of Exile 2 frames.
//!
//! `PoE` 2 scales its UI strictly by viewport height, capped horizontally at a 2.4:1 aspect ratio
//! (`shown_w = min(w, round(h * 2.4))`, centered with `left_pad = (w - shown_w) / 2`).

use poe2_core::{FrameSnapshot, Rect};

/// Canonical normalized reference height in pixels.
pub const REF_HEIGHT: u32 = 1440;
/// Maximum `PoE` 2 UI aspect ratio before horizontal letterboxing applies.
pub const MAX_UI_ASPECT: f64 = 2.4;

/// Coordinate transform between a captured client frame and its 1440p-normalized view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalizedView {
    pub client_width: u32,
    pub client_height: u32,
    pub shown_width: u32,
    pub left_pad: u32,
    /// Raw `PoE` 2 UI height scale (`client_height / 1440.0`).
    pub scale: f64,
    pub ref_width: u32,
    pub ref_height: u32,
}

impl NormalizedView {
    /// Computes the `PoE` 2 height-only scaling geometry for a client area of `width x height`.
    #[must_use]
    pub fn from_dimensions(width: u32, height: u32) -> Self {
        if width == 0 || height == 0 {
            return Self {
                client_width: width,
                client_height: height,
                shown_width: 0,
                left_pad: 0,
                scale: 0.0,
                ref_width: 0,
                ref_height: 0,
            };
        }

        let max_shown = (f64::from(height) * MAX_UI_ASPECT).round().max(1.0) as u32;
        let shown_width = width.min(max_shown);
        let left_pad = (width - shown_width) / 2;
        let scale = f64::from(height) / f64::from(REF_HEIGHT);

        let (ref_width, ref_height) = if height == REF_HEIGHT {
            (shown_width, REF_HEIGHT)
        } else {
            let rw = (f64::from(shown_width) / scale).round().max(1.0) as u32;
            (rw, REF_HEIGHT)
        };

        Self {
            client_width: width,
            client_height: height,
            shown_width,
            left_pad,
            scale,
            ref_width,
            ref_height,
        }
    }

    #[inline]
    fn pixel_scale(&self) -> f64 {
        if self.ref_height == 0 {
            0.0
        } else {
            f64::from(self.client_height) / f64::from(self.ref_height)
        }
    }

    /// Maps a rectangle in normalized 1440p coordinates back to client pixel coordinates.
    #[must_use]
    pub fn to_client_rect(&self, ref_rect: Rect) -> Rect {
        let s = self.pixel_scale();
        if s <= 0.0 || self.client_width == 0 || self.client_height == 0 {
            return Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            };
        }

        let x1 = self
            .left_pad
            .saturating_add((f64::from(ref_rect.x) * s).round().max(0.0) as u32)
            .min(self.client_width);
        let y1 = ((f64::from(ref_rect.y) * s).round().max(0.0) as u32).min(self.client_height);
        let x2 = self
            .left_pad
            .saturating_add(
                (f64::from(ref_rect.x.saturating_add(ref_rect.width)) * s)
                    .round()
                    .max(0.0) as u32,
            )
            .min(self.client_width);
        let y2 = ((f64::from(ref_rect.y.saturating_add(ref_rect.height)) * s)
            .round()
            .max(0.0) as u32)
            .min(self.client_height);

        let width = if ref_rect.width == 0 {
            0
        } else {
            x2.saturating_sub(x1).max(u32::from(x1 < self.client_width))
        };
        let height = if ref_rect.height == 0 {
            0
        } else {
            y2.saturating_sub(y1)
                .max(u32::from(y1 < self.client_height))
        };

        Rect {
            x: x1,
            y: y1,
            width,
            height,
        }
    }

    /// Maps a rectangle in client pixel coordinates into normalized 1440p coordinates.
    #[must_use]
    pub fn to_ref_rect(&self, client_rect: Rect) -> Rect {
        let s = self.pixel_scale();
        if s <= 0.0 || self.ref_width == 0 || self.ref_height == 0 {
            return Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            };
        }

        let rel_x1 = client_rect.x.saturating_sub(self.left_pad);
        let rel_x2 = client_rect
            .x
            .saturating_add(client_rect.width)
            .saturating_sub(self.left_pad);

        let x1 = ((f64::from(rel_x1) / s).round().max(0.0) as u32).min(self.ref_width);
        let y1 = ((f64::from(client_rect.y) / s).round().max(0.0) as u32).min(self.ref_height);
        let x2 = ((f64::from(rel_x2) / s).round().max(0.0) as u32).min(self.ref_width);
        let y2 = ((f64::from(client_rect.y.saturating_add(client_rect.height)) / s)
            .round()
            .max(0.0) as u32)
            .min(self.ref_height);

        let width = if client_rect.width == 0 {
            0
        } else {
            x2.saturating_sub(x1).max(u32::from(x1 < self.ref_width))
        };
        let height = if client_rect.height == 0 {
            0
        } else {
            y2.saturating_sub(y1).max(u32::from(y1 < self.ref_height))
        };

        Rect {
            x: x1,
            y: y1,
            width,
            height,
        }
    }
}

/// Crops `rect` out of an RGBA8 [`FrameSnapshot`], returning `None` if the frame buffer is
/// malformed, `rect` is empty, or `rect` extends past the frame bounds.
#[must_use]
pub fn crop_rgba(frame: &FrameSnapshot, rect: Rect) -> Option<FrameSnapshot> {
    if !frame.is_valid() || rect.width == 0 || rect.height == 0 {
        return None;
    }

    let right = rect.x.checked_add(rect.width)?;
    let bottom = rect.y.checked_add(rect.height)?;
    if right > frame.width || bottom > frame.height {
        return None;
    }

    let out_len = FrameSnapshot::expected_byte_len(rect.width, rect.height)?;
    let mut rgba = Vec::with_capacity(out_len);

    let frame_stride = usize::try_from(frame.width).ok()?.checked_mul(4)?;
    let x_offset = usize::try_from(rect.x).ok()?.checked_mul(4)?;
    let row_bytes = usize::try_from(rect.width).ok()?.checked_mul(4)?;
    let y_start = usize::try_from(rect.y).ok()?;
    let y_end = usize::try_from(bottom).ok()?;

    for y in y_start..y_end {
        let start = y.checked_mul(frame_stride)?.checked_add(x_offset)?;
        let end = start.checked_add(row_bytes)?;
        rgba.extend_from_slice(&frame.rgba[start..end]);
    }

    Some(FrameSnapshot {
        width: rect.width,
        height: rect.height,
        rgba,
    })
}

/// Computes RGB Normalized Cross-Correlation (`[-1.0, 1.0]`) between `patch` and `template`,
/// evaluating only pixels whose `template` alpha channel is `>= alpha_threshold`.
///
/// Returns `None` if dimensions differ, buffers are invalid, fewer than 2 pixels pass the mask,
/// or either signal has zero variance.
#[must_use]
pub fn compute_masked_ncc(
    patch: &FrameSnapshot,
    template: &FrameSnapshot,
    alpha_threshold: u8,
) -> Option<f64> {
    if patch.width != template.width
        || patch.height != template.height
        || !patch.is_valid()
        || !template.is_valid()
    {
        return None;
    }

    let (patch_pixels, _) = patch.rgba.as_chunks::<4>();
    let (template_pixels, _) = template.rgba.as_chunks::<4>();

    let mut sum_p = 0.0_f64;
    let mut sum_t = 0.0_f64;
    let mut unmasked_pixels = 0_u64;

    for (p, t) in patch_pixels.iter().zip(template_pixels) {
        if t[3] < alpha_threshold {
            continue;
        }
        sum_p += f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2]);
        sum_t += f64::from(t[0]) + f64::from(t[1]) + f64::from(t[2]);
        unmasked_pixels += 1;
    }

    if unmasked_pixels < 2 {
        return None;
    }

    let channel_count = (unmasked_pixels * 3) as f64;
    let mean_p = sum_p / channel_count;
    let mean_t = sum_t / channel_count;

    let mut cov = 0.0_f64;
    let mut var_p = 0.0_f64;
    let mut var_t = 0.0_f64;

    for (p, t) in patch_pixels.iter().zip(template_pixels) {
        if t[3] < alpha_threshold {
            continue;
        }
        for c in 0..3 {
            let dp = f64::from(p[c]) - mean_p;
            let dt = f64::from(t[c]) - mean_t;
            cov += dp * dt;
            var_p += dp * dp;
            var_t += dt * dt;
        }
    }

    let denom = (var_p * var_t).sqrt();
    if denom <= 1e-12 {
        return None;
    }

    Some((cov / denom).clamp(-1.0, 1.0))
}

/// Normalizes any captured `PoE` 2 client frame to 1440p UI scale (cropping ultrawide side padding
/// beyond 2.4:1).
///
/// Performs a zero-resample clone ONLY when `frame.height == 1440 && left_pad == 0`, a direct crop
/// when `frame.height == 1440 && left_pad > 0`, box-area downscaling when `scale > 1.0`, and
/// bilinear upscaling when `scale < 1.0`.
#[must_use]
pub fn normalize_to_1440(frame: &FrameSnapshot) -> (NormalizedView, FrameSnapshot) {
    let view = NormalizedView::from_dimensions(frame.width, frame.height);
    if !frame.is_valid() || view.ref_width == 0 || view.ref_height == 0 {
        return (
            view,
            FrameSnapshot {
                width: 0,
                height: 0,
                rgba: Vec::new(),
            },
        );
    }

    if frame.height == REF_HEIGHT && view.left_pad == 0 {
        return (view, frame.clone());
    }

    if frame.height == REF_HEIGHT {
        let cropped = crop_rgba(
            frame,
            Rect {
                x: view.left_pad,
                y: 0,
                width: view.shown_width,
                height: frame.height,
            },
        )
        .unwrap_or_else(|| frame.clone());
        return (view, cropped);
    }

    let normalized = if view.scale > 1.0 {
        resize_region_box_area(
            frame,
            view.left_pad,
            0,
            view.shown_width,
            frame.height,
            view.ref_width,
            view.ref_height,
        )
    } else {
        resize_region_bilinear(
            frame,
            view.left_pad,
            0,
            view.shown_width,
            frame.height,
            view.ref_width,
            view.ref_height,
        )
    };
    (view, normalized)
}

/// Fast box-area downsampler over a source sub-rectangle.
#[must_use]
pub(crate) fn resize_region_box_area(
    src: &FrameSnapshot,
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> FrameSnapshot {
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let scale_x = f64::from(src_w) / f64::from(dst_w);
    let scale_y = f64::from(src_h) / f64::from(dst_h);
    let src_stride = (src.width as usize) * 4;
    let dst_stride = (dst_w as usize) * 4;

    // Precompute horizontal [x0, x1) source ranges and reciprocal weights.
    let mut x_ranges = Vec::with_capacity(dst_w as usize);
    for dx in 0..dst_w {
        let fx0 = f64::from(src_x) + f64::from(dx) * scale_x;
        let fx1 = f64::from(src_x) + f64::from(dx + 1) * scale_x;
        let ix0 = (fx0.floor() as usize).min(src.width as usize - 1);
        let ix1 = (fx1.ceil() as usize).clamp(ix0 + 1, src.width as usize);
        x_ranges.push((ix0, ix1));
    }

    for dy in 0..dst_h {
        let fy0 = f64::from(src_y) + f64::from(dy) * scale_y;
        let fy1 = f64::from(src_y) + f64::from(dy + 1) * scale_y;
        let row_y0 = (fy0.floor() as usize).min(src.height as usize - 1);
        let row_y1 = (fy1.ceil() as usize).clamp(row_y0 + 1, src.height as usize);
        let dst_row = &mut out[(dy as usize) * dst_stride..(dy as usize + 1) * dst_stride];

        for (dx, &(ix0, ix1)) in x_ranges.iter().enumerate() {
            let mut r = 0u32;
            let mut g = 0u32;
            let mut b = 0u32;
            let mut a = 0u32;
            let count = ((row_y1 - row_y0) * (ix1 - ix0)) as u32;

            for sy in row_y0..row_y1 {
                let row = &src.rgba[sy * src_stride..];
                for sx in ix0..ix1 {
                    let off = sx * 4;
                    r += u32::from(row[off]);
                    g += u32::from(row[off + 1]);
                    b += u32::from(row[off + 2]);
                    a += u32::from(row[off + 3]);
                }
            }
            let half = count / 2;
            let doff = dx * 4;
            dst_row[doff] = ((r + half) / count) as u8;
            dst_row[doff + 1] = ((g + half) / count) as u8;
            dst_row[doff + 2] = ((b + half) / count) as u8;
            dst_row[doff + 3] = ((a + half) / count) as u8;
        }
    }

    FrameSnapshot {
        width: dst_w,
        height: dst_h,
        rgba: out,
    }
}

/// Fast bilinear resampler over a source sub-rectangle (used for upscaling and icon resizing).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn resize_region_bilinear(
    src: &FrameSnapshot,
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> FrameSnapshot {
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let max_x = (src_x + src_w).saturating_sub(1).min(src.width - 1);
    let max_y = (src_y + src_h).saturating_sub(1).min(src.height - 1);
    let scale_x = f64::from(src_w) / f64::from(dst_w);
    let scale_y = f64::from(src_h) / f64::from(dst_h);
    let src_stride = (src.width as usize) * 4;
    let dst_stride = (dst_w as usize) * 4;

    // Precompute horizontal indices and 8-bit fixed-point weights for speed.
    let mut x_lut = Vec::with_capacity(dst_w as usize);
    for dx in 0..dst_w {
        let fx = (f64::from(src_x) + (f64::from(dx) + 0.5) * scale_x - 0.5)
            .clamp(f64::from(src_x), f64::from(max_x));
        let x0 = fx.floor() as usize;
        let x1 = (x0 + 1).min(max_x as usize);
        let wx = ((fx - (x0 as f64)) * 256.0).round() as u32;
        x_lut.push((x0 * 4, x1 * 4, wx));
    }

    for dy in 0..dst_h {
        let fy = (f64::from(src_y) + (f64::from(dy) + 0.5) * scale_y - 0.5)
            .clamp(f64::from(src_y), f64::from(max_y));
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(max_y as usize);
        let wy = ((fy - (y0 as f64)) * 256.0).round() as u32;
        let iwy = 256 - wy;

        let row0 = &src.rgba[y0 * src_stride..(y0 + 1) * src_stride];
        let row1 = &src.rgba[y1 * src_stride..(y1 + 1) * src_stride];
        let dst_row = &mut out[(dy as usize) * dst_stride..(dy as usize + 1) * dst_stride];

        for (dx, &(o0, o1, wx)) in x_lut.iter().enumerate() {
            let iwx = 256 - wx;
            let w00 = iwx * iwy;
            let w10 = wx * iwy;
            let w01 = iwx * wy;
            let w11 = wx * wy;
            let doff = dx * 4;
            for c in 0..4 {
                let v = u32::from(row0[o0 + c]) * w00
                    + u32::from(row0[o1 + c]) * w10
                    + u32::from(row1[o0 + c]) * w01
                    + u32::from(row1[o1 + c]) * w11;
                dst_row[doff + c] = ((v + 32_768) >> 16) as u8;
            }
        }
    }

    FrameSnapshot {
        width: dst_w,
        height: dst_h,
        rgba: out,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn make_frame(width: u32, height: u32, pixels: &[[u8; 4]]) -> FrameSnapshot {
        FrameSnapshot {
            width,
            height,
            rgba: pixels.iter().flatten().copied().collect(),
        }
    }

    fn solid_frame(w: u32, h: u32, px: [u8; 4]) -> FrameSnapshot {
        let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _ in 0..(w as usize * h as usize) {
            rgba.extend_from_slice(&px);
        }
        FrameSnapshot {
            width: w,
            height: h,
            rgba,
        }
    }

    #[test]
    fn crop_rgba_extracts_exact_subregion() {
        let frame = make_frame(
            3,
            2,
            &[
                [1, 0, 0, 255],
                [2, 0, 0, 255],
                [3, 0, 0, 255],
                [4, 0, 0, 255],
                [5, 0, 0, 255],
                [6, 0, 0, 255],
            ],
        );

        let cropped = crop_rgba(
            &frame,
            Rect {
                x: 1,
                y: 0,
                width: 2,
                height: 2,
            },
        )
        .expect("in-bounds crop should succeed");

        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(
            cropped.rgba,
            vec![
                2, 0, 0, 255, 3, 0, 0, 255, // row 0
                5, 0, 0, 255, 6, 0, 0, 255, // row 1
            ]
        );
    }

    #[test]
    fn crop_rgba_rejects_oob_empty_and_malformed_frames() {
        let frame = make_frame(2, 2, &[[10, 20, 30, 255]; 4]);

        assert!(
            crop_rgba(
                &frame,
                Rect {
                    x: 1,
                    y: 0,
                    width: 2,
                    height: 1
                }
            )
            .is_none()
        );
        assert!(
            crop_rgba(
                &frame,
                Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 1
                }
            )
            .is_none()
        );

        let broken = FrameSnapshot {
            width: 2,
            height: 2,
            rgba: vec![0; 12],
        };
        assert!(
            crop_rgba(
                &broken,
                Rect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1
                }
            )
            .is_none()
        );
    }

    #[test]
    fn masked_ncc_matches_identical_and_ignores_transparent_template_pixels() {
        let template = make_frame(
            2,
            2,
            &[
                [10, 20, 30, 255],
                [200, 150, 100, 255],
                [50, 100, 150, 255],
                [0, 0, 0, 0], // masked out
            ],
        );
        let patch = make_frame(
            2,
            2,
            &[
                [10, 20, 30, 255],
                [200, 150, 100, 255],
                [50, 100, 150, 255],
                [255, 0, 255, 255], // arbitrary noise in masked slot
            ],
        );

        let score = compute_masked_ncc(&patch, &template, 128).expect("valid ncc");
        assert!((score - 1.0).abs() < 1e-12, "expected 1.0, got {score}");
    }

    #[test]
    fn masked_ncc_is_negative_one_for_inverted_signal_and_none_for_flat() {
        let template = make_frame(2, 1, &[[20, 40, 60, 255], [220, 180, 140, 255]]);
        let inverted = make_frame(2, 1, &[[235, 215, 195, 255], [35, 75, 115, 255]]);
        let score = compute_masked_ncc(&inverted, &template, 128).expect("valid ncc");
        assert!((score + 1.0).abs() < 1e-12, "expected -1.0, got {score}");

        let flat = make_frame(2, 1, &[[100, 100, 100, 255], [100, 100, 100, 255]]);
        assert!(compute_masked_ncc(&flat, &template, 128).is_none());
    }

    #[test]
    fn geometry_matches_poe2_scaling_across_common_resolutions() {
        // 1080p (16:9)
        let v1080 = NormalizedView::from_dimensions(1920, 1080);
        assert_eq!(v1080.shown_width, 1920);
        assert_eq!(v1080.left_pad, 0);
        assert!((v1080.scale - 0.75).abs() < 1e-9);
        assert_eq!((v1080.ref_width, v1080.ref_height), (2560, 1440));

        // 1440p (16:9)
        let v1440 = NormalizedView::from_dimensions(2560, 1440);
        assert_eq!(v1440.shown_width, 2560);
        assert_eq!(v1440.left_pad, 0);
        assert!((v1440.scale - 1.0).abs() < 1e-9);
        assert_eq!((v1440.ref_width, v1440.ref_height), (2560, 1440));

        // 4K 2160p (16:9)
        let v4k = NormalizedView::from_dimensions(3840, 2160);
        assert_eq!(v4k.shown_width, 3840);
        assert_eq!(v4k.left_pad, 0);
        assert!((v4k.scale - 1.5).abs() < 1e-9);
        assert_eq!((v4k.ref_width, v4k.ref_height), (2560, 1440));

        // 3440x1440 (21:9 ultrawide: 3440 <= 1440 * 2.4 = 3456 -> no side padding)
        let ultrawide = NormalizedView::from_dimensions(3440, 1440);
        assert_eq!(ultrawide.shown_width, 3440);
        assert_eq!(ultrawide.left_pad, 0);
        assert_eq!((ultrawide.ref_width, ultrawide.ref_height), (3440, 1440));

        // 5120x1440 (32:9 super-ultrawide: capped at 3456 with 832px side padding)
        let super_wide = NormalizedView::from_dimensions(5120, 1440);
        assert_eq!(super_wide.shown_width, 3456);
        assert_eq!(super_wide.left_pad, 832);
        assert_eq!((super_wide.ref_width, super_wide.ref_height), (3456, 1440));
    }

    #[test]
    fn rect_round_trips_across_1080p_4k_and_super_ultrawide() {
        let ref_rect = Rect {
            x: 416,
            y: 356,
            width: 842,
            height: 702,
        };

        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160), (5120, 1440)] {
            let view = NormalizedView::from_dimensions(w, h);
            let client = view.to_client_rect(ref_rect);
            let back = view.to_ref_rect(client);
            assert!(back.x.abs_diff(ref_rect.x) <= 2, "{w}x{h}: {back:?}");
            assert!(back.y.abs_diff(ref_rect.y) <= 2, "{w}x{h}: {back:?}");
            assert!(
                back.width.abs_diff(ref_rect.width) <= 2,
                "{w}x{h}: {back:?}"
            );
            assert!(
                back.height.abs_diff(ref_rect.height) <= 2,
                "{w}x{h}: {back:?}"
            );
        }
    }

    #[test]
    fn normalize_passthrough_downscale_and_upscale_preserve_pixels() {
        // Exact 1440p passthrough (left_pad == 0)
        let exact = solid_frame(200, 1440, [10, 20, 30, 255]);
        let (v_exact, out_exact) = normalize_to_1440(&exact);
        assert_eq!((out_exact.width, out_exact.height), (200, 1440));
        assert_eq!(
            v_exact.to_client_rect(Rect {
                x: 50,
                y: 100,
                width: 40,
                height: 60
            }),
            Rect {
                x: 50,
                y: 100,
                width: 40,
                height: 60
            }
        );

        // Near-1440p (1420p / 1460p) MUST resample to exact 1440p (no passthrough tolerance)
        let near_below = solid_frame(2524, 1420, [10, 20, 30, 255]);
        let (v_below, out_below) = normalize_to_1440(&near_below);
        assert_eq!((v_below.ref_width, v_below.ref_height), (2560, 1440));
        assert_eq!((out_below.width, out_below.height), (2560, 1440));

        let near_above = solid_frame(2596, 1460, [10, 20, 30, 255]);
        let (v_above, out_above) = normalize_to_1440(&near_above);
        assert_eq!((v_above.ref_width, v_above.ref_height), (2560, 1440));
        assert_eq!((out_above.width, out_above.height), (2560, 1440));

        // Upscale 100x720 -> 200x1440
        let small = solid_frame(100, 720, [40, 80, 120, 255]);
        let (_, up) = normalize_to_1440(&small);
        assert_eq!((up.width, up.height), (200, 1440));
        assert_eq!(&up.rgba[0..4], &[40, 80, 120, 255]);

        // Downscale 150x2160 -> 100x1440
        let big = solid_frame(150, 2160, [200, 150, 100, 255]);
        let (_, down) = normalize_to_1440(&big);
        assert_eq!((down.width, down.height), (100, 1440));
        assert_eq!(&down.rgba[0..4], &[200, 150, 100, 255]);
    }
}
