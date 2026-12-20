//! In-memory `Rgb565` framebuffer backed by a PSRAM allocation.
//!
//! Every frame the render task draws the composed avatar into this buffer
//! and then blits the whole buffer to the LCD in a single `fill_contiguous`
//! (which mipidsi overrides as one `CASET`/`RASET`/`RAMWR` + bulk SPI
//! write). The buffer eliminates the `target.clear(WHITE)` flicker that
//! direct-draw produces at 30 FPS.
//!
//! 320 × 240 × 2 bytes = 150 KiB — too large for internal SRAM, so the
//! Vec is allocated via `esp_alloc::psram_allocator!` registered in
//! `main`.
//!
//! ## Dirty-rectangle clearing
//!
//! A full 153 600-byte clear of the PSRAM framebuffer takes ~25 ms on
//! device (r9 measurement) — most of the 33 ms render period and a major
//! source of core-0 starvation for the 10 ms IMU poll. The buffer
//! therefore tracks the bounding box of every pixel written since the
//! last `clear(color)`: when `clear` is called with the same background
//! colour as the previous frame, only that rectangle is repainted.
//! Everything outside it is invariant background by construction (the
//! buffer starts background-filled and every write is recorded). A
//! background-colour change (palette switch) still performs a full
//! repaint so no stale pixels survive.

use alloc::vec;
use alloc::vec::Vec;

use embedded_graphics::{
    Pixel,
    draw_target::DrawTarget,
    geometry::{OriginDimensions, Size},
    pixelcolor::{Rgb565, RgbColor},
    primitives::Rectangle,
};

/// LCD canvas width in pixels.
pub const WIDTH: u32 = 320;
/// LCD canvas height in pixels.
pub const HEIGHT: u32 = 240;

/// Half-open pixel bounding box (`min` inclusive, `max` exclusive).
#[derive(Clone, Copy)]
struct DirtyRect {
    /// Left column.
    min_x: u32,
    /// Top row.
    min_y: u32,
    /// One past the rightmost written column.
    max_x: u32,
    /// One past the bottommost written row.
    max_y: u32,
}

/// `Rgb565` framebuffer with the same row-major layout the ILI9342C expects.
///
/// Implements [`DrawTarget`] with `Infallible` errors; out-of-bounds pixel
/// writes are silently dropped, matching embedded-graphics' `OriginDimensions`
/// clipping contract.
pub struct Framebuffer {
    /// Row-major pixel buffer of length `WIDTH * HEIGHT`, allocated in PSRAM.
    pixels: Vec<Rgb565>,
    /// Background colour of the most recently cleared frame.
    background: Rgb565,
    /// Bounding box of pixels written since the last `clear`.
    dirty: Option<DirtyRect>,
    /// Whether the most recent [`clear`](DrawTarget::clear) repainted the
    /// entire canvas because the background colour changed.
    last_clear_full: bool,
}

impl Framebuffer {
    /// Allocate a new framebuffer, initialized to white. Expects an
    /// `esp_alloc` PSRAM region to be registered; otherwise the 150 KiB
    /// `vec![]` overflows the 72 KiB internal SRAM heap.
    #[must_use]
    pub fn new() -> Self {
        // `as usize` is lossless: WIDTH*HEIGHT = 76_800 fits in u32 and usize.
        let len = (WIDTH as usize).saturating_mul(HEIGHT as usize);
        Self {
            pixels: vec![Rgb565::WHITE; len],
            background: Rgb565::WHITE,
            dirty: None,
            last_clear_full: false,
        }
    }

    /// Borrow the underlying pixel slice (row-major, `WIDTH * HEIGHT` long).
    /// Consumed by the blit path to feed one iterator to `fill_contiguous`.
    #[must_use]
    pub fn as_slice(&self) -> &[Rgb565] {
        &self.pixels
    }

    /// Bounding box of every pixel written since the last `clear`, as a
    /// half-open `(min_x, min_y, max_x, max_y)` rectangle. `None` when
    /// nothing has been drawn into the current frame. The render task
    /// unions this with the previous frame's box to blit only the LCD
    /// region that can differ, instead of streaming all 153 600 bytes
    /// (~65 ms over SPI) on every animated frame.
    #[must_use]
    pub fn dirty_bounds(&self) -> Option<(u32, u32, u32, u32)> {
        self.dirty
            .map(|r| (r.min_x, r.min_y, r.max_x, r.max_y))
    }

    /// True when the most recent `clear` repainted the whole canvas
    /// (background colour change). The LCD outside the union of the
    /// last two dirty boxes is stale in that case, so the render task
    /// must fall back to a full-frame blit.
    #[must_use]
    pub const fn last_clear_was_full(&self) -> bool {
        self.last_clear_full
    }

    /// Expand the dirty box to include `(x, y)` (caller-clipped).
    fn mark_pixel(&mut self, x: u32, y: u32) {
        match &mut self.dirty {
            Some(rect) => {
                rect.min_x = rect.min_x.min(x);
                rect.min_y = rect.min_y.min(y);
                rect.max_x = rect.max_x.max(x + 1);
                rect.max_y = rect.max_y.max(y + 1);
            }
            None => {
                self.dirty = Some(DirtyRect {
                    min_x: x,
                    min_y: y,
                    max_x: x + 1,
                    max_y: y + 1,
                });
            }
        }
    }

    /// Expand the dirty box to include the half-open rectangle.
    fn mark_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let max_x = x.saturating_add(width);
        let max_y = y.saturating_add(height);
        match &mut self.dirty {
            Some(rect) => {
                rect.min_x = rect.min_x.min(x);
                rect.min_y = rect.min_y.min(y);
                rect.max_x = rect.max_x.max(max_x);
                rect.max_y = rect.max_y.max(max_y);
            }
            None => {
                self.dirty = Some(DirtyRect {
                    min_x: x,
                    min_y: y,
                    max_x,
                    max_y,
                });
            }
        }
    }

    /// Fill an already-clipped, non-empty rectangle without touching the
    /// dirty tracking (used by `clear` and `fill_solid`).
    fn fill_rect_raw(&mut self, rect: DirtyRect, color: Rgb565) {
        let width = rect.max_x.saturating_sub(rect.min_x);
        let Ok(span) = usize::try_from(width) else {
            return;
        };
        for row_y in rect.min_y..rect.max_y {
            let Ok(start_idx) =
                usize::try_from(row_y.saturating_mul(WIDTH).saturating_add(rect.min_x))
            else {
                continue;
            };
            let end_idx = start_idx.saturating_add(span);
            if let Some(row_slice) = self.pixels.get_mut(start_idx..end_idx) {
                row_slice.fill(color);
            }
        }
    }
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginDimensions for Framebuffer {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for Framebuffer {
    type Color = Rgb565;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if point.x < 0 || point.y < 0 {
                continue;
            }
            let Ok(x) = u32::try_from(point.x) else {
                continue;
            };
            let Ok(y) = u32::try_from(point.y) else {
                continue;
            };
            if x >= WIDTH || y >= HEIGHT {
                continue;
            }
            let Ok(idx) = usize::try_from(y.saturating_mul(WIDTH).saturating_add(x)) else {
                continue;
            };
            if let Some(cell) = self.pixels.get_mut(idx) {
                *cell = color;
                self.mark_pixel(x, y);
            }
        }
        Ok(())
    }

    /// Clear the previous frame's drawn bounding box (or repaint the whole
    /// canvas when the background colour changes). At `76_800` pixels a
    /// full PSRAM clear costs ~25 ms; the dirty box is typically a small
    /// fraction of that.
    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        if self.background != color {
            self.pixels.fill(color);
            self.background = color;
            self.dirty = None;
            self.last_clear_full = true;
            return Ok(());
        }
        self.last_clear_full = false;
        if let Some(rect) = self.dirty.take() {
            self.fill_rect_raw(rect, color);
        }
        Ok(())
    }

    /// Fast path for rectangular fills (used by `Face::draw`'s eye/mouth
    /// ellipse bounding operations). Clips to the canvas, records the
    /// rectangle in the dirty box, then memsets each row in the overlap —
    /// much cheaper than the default `fill_contiguous` chain, which would
    /// iterate `76_800` pixels regardless of rect size.
    fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> Result<(), Self::Error> {
        let canvas = Rectangle::new(
            embedded_graphics::geometry::Point::zero(),
            Size::new(WIDTH, HEIGHT),
        );
        let clipped = area.intersection(&canvas);
        if clipped.size.width == 0 || clipped.size.height == 0 {
            return Ok(());
        }
        let Ok(x) = u32::try_from(clipped.top_left.x) else {
            return Ok(());
        };
        let Ok(y) = u32::try_from(clipped.top_left.y) else {
            return Ok(());
        };
        let width = clipped.size.width;
        let height = clipped.size.height;
        self.mark_rect(x, y, width, height);
        self.fill_rect_raw(
            DirtyRect {
                min_x: x,
                min_y: y,
                max_x: x.saturating_add(width),
                max_y: y.saturating_add(height),
            },
            color,
        );
        Ok(())
    }
}
