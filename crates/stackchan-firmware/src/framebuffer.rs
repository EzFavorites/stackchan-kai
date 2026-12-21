//! In-memory `Rgb565` framebuffer backed by a PSRAM allocation.
//!
//! Every frame the render task draws the composed avatar into this buffer
//! and then blits the dirty bands to the LCD (mipidsi lowers each band to
//! a `CASET`/`RASET`/`RAMWR` window plus a bulk SPI write). The buffer
//! eliminates the `target.clear(WHITE)` flicker that direct-draw produces
//! at 30 FPS.
//!
//! 320 × 240 × 2 bytes = 150 KiB — too large for internal SRAM, so the
//! Vec is allocated via `esp_alloc::psram_allocator!` registered in
//! `main`.
//!
//! ## Per-band dirty tracking
//!
//! A full 153 600-byte clear of the PSRAM framebuffer takes ~25 ms on
//! device (r9 measurement) — most of the 33 ms render period and a major
//! source of core-0 starvation for the 10 ms IMU poll. The buffer therefore
//! tracks dirtiness per horizontal blit band (20 rows, 12 bands) as one
//! half-open x-span per band via [`DirtyBands`]: when `clear` is called
//! with the same background colour as the previous frame, only the dirty
//! spans of each band are repainted. Everything outside them is invariant
//! background by construction (the buffer starts background-filled and
//! every write is recorded). A background-colour change (palette switch)
//! still performs a full repaint so no stale pixels survive.
//!
//! Band granularity matches the render task's blit bands, so the blit can
//! skip clean bands and push a tight x-span per dirty band instead of one
//! bounding box that would cover the whole canvas whenever the eyes and
//! mouth are both animating.

use alloc::vec;
use alloc::vec::Vec;

use embedded_graphics::{
    Pixel,
    draw_target::DrawTarget,
    geometry::{OriginDimensions, Size},
    pixelcolor::{Rgb565, RgbColor},
    primitives::Rectangle,
};
use stackchan_core::{BAND_COUNT, BAND_ROWS, CANVAS_HEIGHT, CANVAS_WIDTH, DirtyBands};

/// LCD canvas width in pixels.
pub const WIDTH: u32 = 320;
/// LCD canvas height in pixels.
pub const HEIGHT: u32 = 240;

// The band tracker's clipping and band table must describe this canvas.
const _: () = assert!(WIDTH == CANVAS_WIDTH && HEIGHT == CANVAS_HEIGHT);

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
    /// Per-band x-spans of pixels written since the last `clear`.
    dirty: DirtyBands,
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
            dirty: DirtyBands::EMPTY,
            last_clear_full: false,
        }
    }

    /// Borrow the underlying pixel slice (row-major, `WIDTH * HEIGHT` long).
    /// Consumed by the blit path to feed one iterator to `fill_contiguous`.
    #[must_use]
    pub fn as_slice(&self) -> &[Rgb565] {
        &self.pixels
    }

    /// Per-band dirty x-spans of every pixel written since the last
    /// `clear`. The render task unions this with the previous frame's
    /// bands to blit only the LCD regions that can differ, instead of
    /// streaming all 153 600 bytes (~65 ms over SPI) on every animated
    /// frame.
    #[must_use]
    pub const fn dirty_bands(&self) -> DirtyBands {
        self.dirty
    }

    /// True when the most recent `clear` repainted the whole canvas
    /// (background colour change). The LCD outside the union of the
    /// last two frames' dirty bands is stale in that case, so the render
    /// task must fall back to a full-frame blit.
    #[must_use]
    pub const fn last_clear_was_full(&self) -> bool {
        self.last_clear_full
    }

    /// Return the current dirty spans and reset the tracker without
    /// repainting any pixels.
    ///
    /// Used by the element-level diff-redraw path (`Face::draw_diff`),
    /// which never calls `clear` — so it must not inherit the previous
    /// frame's spans, or the blit would push unchanged regions with
    /// identical pixels. The diff path repaints only the regions it
    /// erases and redraws, and those fills mark themselves.
    pub const fn consume_dirty(&mut self) -> DirtyBands {
        core::mem::replace(&mut self.dirty, DirtyBands::EMPTY)
    }

    /// Expand the dirty band span to include `(x, y)` (caller-clipped).
    fn mark_pixel(&mut self, x: u32, y: u32) {
        self.dirty.mark_rect(x, y, 1, 1);
    }

    /// Expand the dirty band spans to include the half-open rectangle.
    fn mark_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        self.dirty.mark_rect(x, y, width, height);
    }

    /// Fill the clipped, non-empty half-open rectangle `[x0, x1) × [y0, y1)`
    /// without touching the dirty tracking (used by `clear` and
    /// `fill_solid`).
    fn fill_span(&mut self, x0: u32, x1: u32, y0: u32, y1: u32, color: Rgb565) {
        let Ok(width) = usize::try_from(x1.saturating_sub(x0)) else {
            return;
        };
        for row_y in y0..y1 {
            let Ok(start_idx) = usize::try_from(row_y.saturating_mul(WIDTH).saturating_add(x0))
            else {
                continue;
            };
            let end_idx = start_idx.saturating_add(width);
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

    /// Clear the previous frame's dirty spans (or repaint the whole
    /// canvas when the background colour changes). At `76_800` pixels a
    /// full PSRAM clear costs ~25 ms; the dirty spans are typically a
    /// small fraction of that.
    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        if self.background != color {
            self.pixels.fill(color);
            self.background = color;
            self.dirty = DirtyBands::EMPTY;
            self.last_clear_full = true;
            return Ok(());
        }
        self.last_clear_full = false;
        let dirty = core::mem::replace(&mut self.dirty, DirtyBands::EMPTY);
        for band in 0..BAND_COUNT {
            let Some((x0, x1)) = dirty.band(band) else {
                continue;
            };
            let Ok(band_index) = u32::try_from(band) else {
                continue;
            };
            let y0 = band_index.saturating_mul(BAND_ROWS);
            let y1 = y0.saturating_add(BAND_ROWS).min(HEIGHT);
            self.fill_span(x0, x1, y0, y1, color);
        }
        Ok(())
    }

    /// Fast path for rectangular fills (used by `Face::draw`'s eye/mouth
    /// ellipse bounding operations). Clips to the canvas, records the
    /// rectangle in the dirty band spans, then memsets each row in the
    /// overlap — much cheaper than the default `fill_contiguous` chain,
    /// which would iterate `76_800` pixels regardless of rect size.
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
        self.fill_span(
            x,
            x.saturating_add(width),
            y,
            y.saturating_add(height),
            color,
        );
        Ok(())
    }
}
