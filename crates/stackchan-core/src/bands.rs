//! Horizontal blit-band dirty tracking for the 320×240 LCD canvas.
//!
//! The render task blits the framebuffer to the LCD in horizontal bands
//! (see [`BAND_ROWS`]). Tracking dirtiness at the same band granularity —
//! one half-open x-span per band — lets the blit skip bands that contain
//! no changed pixels, even when changed regions sit in distant parts of
//! the canvas (e.g. eyes near the top and a mouth near the bottom, whose
//! single bounding box would cover almost the whole face).
//!
//! [`DirtyBands`] is pure integer data with no HAL dependencies so both
//! the firmware framebuffer and host tests share the same logic.

/// Canvas width the band tracker clips against, in pixels.
pub const CANVAS_WIDTH: u32 = 320;
/// Canvas height the band tracker clips against, in pixels.
pub const CANVAS_HEIGHT: u32 = 240;
/// Rows per horizontal blit band.
pub const BAND_ROWS: u32 = 20;
/// Number of horizontal bands covering [`CANVAS_HEIGHT`].
pub const BAND_COUNT: usize = 12;

// Keep the band table and canvas height consistent at compile time.
const _: () = assert!(BAND_COUNT * (BAND_ROWS as usize) == CANVAS_HEIGHT as usize);

/// Half-open x-span within one band. Empty when `min_x >= max_x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    /// Leftmost dirty column (inclusive).
    min_x: u32,
    /// One past the rightmost dirty column.
    max_x: u32,
}

impl Span {
    /// Empty span marker.
    const EMPTY: Self = Self { min_x: 0, max_x: 0 };

    /// `true` when the span covers no columns.
    const fn is_empty(self) -> bool {
        self.min_x >= self.max_x
    }

    /// Widen to include the non-empty half-open range `[x0, x1)`.
    fn include(&mut self, x0: u32, x1: u32) {
        if self.is_empty() {
            self.min_x = x0;
            self.max_x = x1;
        } else {
            self.min_x = self.min_x.min(x0);
            self.max_x = self.max_x.max(x1);
        }
    }
}

/// Per-band dirty x-spans for one frame of the 320×240 canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyBands {
    /// One span per horizontal band.
    spans: [Span; BAND_COUNT],
}

impl DirtyBands {
    /// No band dirty.
    pub const EMPTY: Self = Self {
        spans: [Span::EMPTY; BAND_COUNT],
    };

    /// Record a rectangle as dirty, clipping it to the canvas.
    ///
    /// Every band overlapping the rectangle's y-range widens its x-span to
    /// cover the rectangle's clipped x-range. Tracking is per band, not
    /// per row, so a rectangle touching only the top row of a band still
    /// marks that band's whole x-span.
    pub fn mark_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let x0 = x.min(CANVAS_WIDTH);
        let y0 = y.min(CANVAS_HEIGHT);
        let x1 = x.saturating_add(width).min(CANVAS_WIDTH);
        let y1 = y.saturating_add(height).min(CANVAS_HEIGHT);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let first_band = y0 / BAND_ROWS;
        let last_band = (y1 - 1) / BAND_ROWS;
        for band in first_band..=last_band {
            let Ok(index) = usize::try_from(band) else {
                continue;
            };
            if let Some(span) = self.spans.get_mut(index) {
                span.include(x0, x1);
            }
        }
    }

    /// Span of `band` as a half-open `(min_x, max_x)` pair, or `None` when
    /// the band is clean or `band` is out of range.
    #[must_use]
    pub fn band(&self, band: usize) -> Option<(u32, u32)> {
        let span = *self.spans.get(band)?;
        if span.is_empty() {
            None
        } else {
            Some((span.min_x, span.max_x))
        }
    }

    /// `true` when no band is dirty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spans.iter().all(|span| span.is_empty())
    }

    /// Per-band union: the dirty spans of both frames.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let mut out = Self::EMPTY;
        for (index, span) in out.spans.iter_mut().enumerate() {
            let a = self.spans[index];
            let b = other.spans[index];
            if a.is_empty() {
                *span = b;
            } else if b.is_empty() {
                *span = a;
            } else {
                *span = Span {
                    min_x: a.min_x.min(b.min_x),
                    max_x: a.max_x.max(b.max_x),
                };
            }
        }
        out
    }

    /// Number of bands with a dirty span.
    #[must_use]
    pub fn dirty_band_count(&self) -> u32 {
        u32::try_from(self.spans.iter().filter(|span| !span.is_empty()).count()).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_bands_have_no_spans() {
        let bands = DirtyBands::EMPTY;
        assert!(bands.is_empty());
        assert_eq!(bands.dirty_band_count(), 0);
        for band in 0..BAND_COUNT {
            assert_eq!(bands.band(band), None);
        }
        assert_eq!(bands.band(BAND_COUNT), None);
    }

    #[test]
    fn mark_rect_marks_every_overlapping_band() {
        let mut bands = DirtyBands::EMPTY;
        // Rows 19..=41 touch bands 0 (0..20), 1 (20..40) and 2 (40..60).
        bands.mark_rect(30, 19, 40, 22);
        assert_eq!(bands.band(0), Some((30, 70)));
        assert_eq!(bands.band(1), Some((30, 70)));
        assert_eq!(bands.band(2), Some((30, 70)));
        assert_eq!(bands.band(3), None);
        assert_eq!(bands.dirty_band_count(), 3);
        assert!(!bands.is_empty());
    }

    #[test]
    fn mark_rect_widens_existing_span_per_band() {
        let mut bands = DirtyBands::EMPTY;
        bands.mark_rect(100, 0, 20, 20); // band 0: [100, 120)
        bands.mark_rect(10, 5, 30, 10); // band 0: [10, 40) ∪ [100, 120)
        bands.mark_rect(200, 25, 40, 5); // band 1: [200, 240)
        assert_eq!(bands.band(0), Some((10, 120)));
        assert_eq!(bands.band(1), Some((200, 240)));
        assert_eq!(bands.band(2), None);
    }

    #[test]
    fn mark_rect_clips_to_canvas() {
        let mut bands = DirtyBands::EMPTY;
        // Starts before the canvas and extends past all four edges.
        bands.mark_rect(0, 0, 1, 1);
        assert_eq!(bands.band(0), Some((0, 1)));

        let mut bands = DirtyBands::EMPTY;
        bands.mark_rect(CANVAS_WIDTH - 1, CANVAS_HEIGHT - 1, 50, 50);
        assert_eq!(
            bands.band(BAND_COUNT - 1),
            Some((CANVAS_WIDTH - 1, CANVAS_WIDTH))
        );
        assert_eq!(bands.dirty_band_count(), 1);

        // Fully off-canvas rectangles are ignored.
        let mut bands = DirtyBands::EMPTY;
        bands.mark_rect(CANVAS_WIDTH, 0, 10, 10);
        bands.mark_rect(0, CANVAS_HEIGHT, 10, 10);
        bands.mark_rect(5, 5, 0, 10);
        bands.mark_rect(5, 5, 10, 0);
        assert!(bands.is_empty());
    }

    #[test]
    fn union_merges_bands_independently() {
        let mut a = DirtyBands::EMPTY;
        a.mark_rect(10, 0, 20, 20); // band 0: [10, 30)
        a.mark_rect(50, 100, 10, 10); // band 5: [50, 60)

        let mut b = DirtyBands::EMPTY;
        b.mark_rect(40, 10, 15, 5); // band 0: [40, 55)
        b.mark_rect(5, 200, 80, 10); // band 10: [5, 85)

        let u = a.union(b);
        assert_eq!(u.band(0), Some((10, 55)));
        assert_eq!(u.band(5), Some((50, 60)));
        assert_eq!(u.band(10), Some((5, 85)));
        assert_eq!(u.dirty_band_count(), 3);
        assert_eq!(u.band(1), None);

        // Union with empty is identity.
        assert_eq!(a.union(DirtyBands::EMPTY), a);
        assert_eq!(DirtyBands::EMPTY.union(a), a);
    }

    #[test]
    fn sparse_dirty_areas_do_not_widen_to_bounding_box() {
        // Eyes near the top-left/right, mouth near the bottom centre.
        // A single bounding box would cover rows 10..200 and full width;
        // per-band tracking keeps the middle bands clean.
        let mut bands = DirtyBands::EMPTY;
        bands.mark_rect(40, 10, 30, 20); // bands 0..1, x [40, 70)
        bands.mark_rect(250, 10, 30, 20); // bands 0..1, x [250, 280)
        bands.mark_rect(130, 180, 60, 20); // band 9, x [130, 190)
        assert_eq!(bands.band(0), Some((40, 280)));
        assert_eq!(bands.band(1), Some((40, 280)));
        assert_eq!(bands.band(2), None);
        assert_eq!(bands.band(8), None);
        assert_eq!(bands.band(9), Some((130, 190)));
        assert_eq!(bands.band(10), None);
        assert_eq!(bands.dirty_band_count(), 3);
    }
}
