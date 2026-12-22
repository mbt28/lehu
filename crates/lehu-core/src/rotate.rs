// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! A panel mounted on its side: the screens are drawn turned into its
//! frame, and touches come back out of it. Two frames: the panel's own, as
//! the display scans it (600 x 1600), and the one the screens are laid out
//! in, as the user sees them (1600 x 600). Pure arithmetic, one place for
//! the display, the screens and the touch.

use serde::{Deserialize, Serialize};

/// `display.rotate`: where the screens' pixels lie in the panel's frame.
/// For screens `W` x `H` (1600 x 600) and their pixel (X, Y), X from the
/// left and Y from the top, on a panel that scans `H` x `W` (600 x 1600):
///
/// - 90: at (x = H - 1 - Y, y = X) of the panel's buffer;
/// - 270: at (x = Y, y = W - 1 - X).
///
/// A touch, raw in the panel's frame, is taken back the same way.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(try_from = "u32", into = "u32")]
pub enum Rotate {
    /// As the panel scans.
    #[default]
    None,
    /// 90: (X, Y) at (H - 1 - Y, X). The screens are turned a quarter
    /// clockwise in the buffer, their top along the panel's right edge.
    Right,
    /// 270: (X, Y) at (Y, W - 1 - X). The opposite turn, their top along
    /// the panel's left edge.
    Left,
}

impl TryFrom<u32> for Rotate {
    type Error = String;

    fn try_from(degrees: u32) -> Result<Self, String> {
        match degrees {
            0 => Ok(Self::None),
            90 => Ok(Self::Right),
            270 => Ok(Self::Left),
            other => Err(format!("{other} is not a rotation: 0, 90 or 270")),
        }
    }
}

impl From<Rotate> for u32 {
    fn from(r: Rotate) -> u32 {
        r.degrees()
    }
}

impl Rotate {
    pub fn degrees(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Right => 90,
            Self::Left => 270,
        }
    }

    /// The screens lie on their side in the panel's frame.
    pub fn turned(self) -> bool {
        self != Self::None
    }

    /// The size of the one frame from the other's: swapped when turned.
    pub fn size(self, width: u32, height: u32) -> (u32, u32) {
        if self.turned() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// The rectangle `w` x `h` at (`x`, `y`) of the screens, which are
    /// `width` x `height`, in the panel's frame: `(x, y, w, h)` there. The
    /// rectangle must lie inside the screens.
    pub fn to_panel(
        self,
        (x, y, w, h): (u32, u32, u32, u32),
        width: u32,
        height: u32,
    ) -> (u32, u32, u32, u32) {
        match self {
            Self::None => (x, y, w, h),
            Self::Right => (height - (y + h), x, h, w),
            Self::Left => (y, width - (x + w), h, w),
        }
    }

    /// The turn that takes the panel's frame back to the screens'.
    #[must_use]
    pub fn back(self) -> Self {
        match self {
            Self::None => Self::None,
            Self::Right => Self::Left,
            Self::Left => Self::Right,
        }
    }

    /// The pixel (`x`, `y`) of a picture `width` x `height` as the user
    /// sees it, in the panel's frame; it may lie outside the picture.
    pub fn pixel(self, (x, y): (i64, i64), width: u32, height: u32) -> (i64, i64) {
        match self {
            Self::None => (x, y),
            Self::Right => (i64::from(height) - 1 - y, x),
            Self::Left => (y, i64::from(width) - 1 - x),
        }
    }

    /// A point in 1/`unit` pixels of such a picture (a pixel's middle
    /// half a pixel in), in the panel's frame, in the same measure: a
    /// pixel's middle lands on the middle of the pixel `pixel` gives.
    pub fn point(self, (x, y): (i64, i64), unit: i64, width: u32, height: u32) -> (i64, i64) {
        match self {
            Self::None => (x, y),
            Self::Right => (i64::from(height) * unit - y, x),
            Self::Left => (y, i64::from(width) * unit - x),
        }
    }

    /// A way on the picture (x right, y down) as it lies in the panel's
    /// frame: turned a quarter with it, its length kept.
    pub fn way(self, (x, y): (i64, i64)) -> (i64, i64) {
        match self {
            Self::None => (x, y),
            Self::Right => (-y, x),
            Self::Left => (y, -x),
        }
    }

    /// The rectangle left, top, right, bottom (the last two outside it)
    /// of such a picture in the panel's frame, the same way; it may reach
    /// outside the picture.
    pub fn edges(
        self,
        (left, top, right, bottom): (i64, i64, i64, i64),
        width: u32,
        height: u32,
    ) -> (i64, i64, i64, i64) {
        let (w, h) = (i64::from(width), i64::from(height));
        match self {
            Self::None => (left, top, right, bottom),
            Self::Right => (h - bottom, left, h - top, right),
            Self::Left => (top, w - right, bottom, w - left),
        }
    }

    /// A touch at (`x`, `y`) of the panel, each `0..=scale` across it, on
    /// the screens, in the same measure.
    pub fn touch(self, x: u16, y: u16, scale: u16) -> (u16, u16) {
        match self {
            Self::None => (x, y),
            Self::Right => (y, scale.saturating_sub(x)),
            Self::Left => (scale.saturating_sub(y), x),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 1600;
    const H: u32 = 600;

    #[test]
    fn the_degrees_and_nothing_else() {
        for (degrees, r) in [(0, Rotate::None), (90, Rotate::Right), (270, Rotate::Left)] {
            assert_eq!(Rotate::try_from(degrees), Ok(r));
            assert_eq!(u32::from(r), degrees);
        }
        assert!(Rotate::try_from(180).is_err());
        assert!(Rotate::try_from(45).is_err());
        assert!(!Rotate::None.turned());
        assert_eq!(Rotate::None.size(W, H), (W, H));
        assert_eq!(Rotate::Right.size(W, H), (H, W));
        assert_eq!(Rotate::Left.size(H, W), (W, H));
    }

    #[test]
    fn rectangles_of_the_screens_in_the_panels_frame() {
        let px = |r: Rotate, x, y| {
            let (px, py, w, h) = r.to_panel((x, y, 1, 1), W, H);
            assert_eq!((w, h), (1, 1));
            (px, py)
        };
        // Not turned: as they are.
        assert_eq!(
            Rotate::None.to_panel((10, 20, 30, 40), W, H),
            (10, 20, 30, 40)
        );
        // Clockwise: the screens' top left is the panel's top right, their
        // top right its bottom right.
        assert_eq!(px(Rotate::Right, 0, 0), (H - 1, 0));
        assert_eq!(px(Rotate::Right, W - 1, 0), (H - 1, W - 1));
        assert_eq!(px(Rotate::Right, 0, H - 1), (0, 0));
        assert_eq!(px(Rotate::Right, W - 1, H - 1), (0, W - 1));
        // The other way: the top left is the bottom left, the top right
        // the top left.
        assert_eq!(px(Rotate::Left, 0, 0), (0, W - 1));
        assert_eq!(px(Rotate::Left, W - 1, 0), (0, 0));
        assert_eq!(px(Rotate::Left, 0, H - 1), (H - 1, W - 1));
        assert_eq!(px(Rotate::Left, W - 1, H - 1), (H - 1, 0));
        // The top bar, 56 rows at full width, is a column of the panel.
        assert_eq!(
            Rotate::Right.to_panel((0, 0, W, 56), W, H),
            (H - 56, 0, 56, W)
        );
        assert_eq!(Rotate::Left.to_panel((0, 0, W, 56), W, H), (0, 0, 56, W));
        // A window: sides swapped, inside the panel, and every pixel of it
        // where the pixel-by-pixel rule puts it.
        for r in [Rotate::Right, Rotate::Left] {
            let (x, y, w, h) = (1300, 500, 280, 80);
            let (px0, py0, pw, ph) = r.to_panel((x, y, w, h), W, H);
            assert_eq!((pw, ph), (h, w));
            assert!(px0 + pw <= H && py0 + ph <= W);
            for (cx, cy) in [
                (x, y),
                (x + w - 1, y),
                (x, y + h - 1),
                (x + w - 1, y + h - 1),
            ] {
                let (qx, qy) = px(r, cx, cy);
                assert!((px0..px0 + pw).contains(&qx) && (py0..py0 + ph).contains(&qy));
            }
            // The whole of the screens is the whole of the panel.
            assert_eq!(r.to_panel((0, 0, W, H), W, H), (0, 0, H, W));
        }
    }

    #[test]
    fn pixels_points_ways_and_edges_follow_the_rectangles_rule() {
        for r in [Rotate::None, Rotate::Right, Rotate::Left] {
            let (pw, ph) = r.size(W, H);
            for (x, y) in [(0i64, 0i64), (1599, 0), (0, 599), (1599, 599), (1234, 77)] {
                // A pixel where its one-pixel rectangle is.
                let (rx, ry, _, _) = r.to_panel((x as u32, y as u32, 1, 1), W, H);
                let p = r.pixel((x, y), W, H);
                assert_eq!(p, (i64::from(rx), i64::from(ry)), "{r:?} {x},{y}");
                // And back again by the opposite turn.
                assert_eq!(r.back().pixel(p, pw, ph), (x, y));
                // Its middle, in sixteenths, on the middle of that pixel.
                let m = r.point((x * 16 + 8, y * 16 + 8), 16, W, H);
                assert_eq!(m, (p.0 * 16 + 8, p.1 * 16 + 8));
                assert_eq!(r.back().point(m, 16, pw, ph), (x * 16 + 8, y * 16 + 8));
            }
            // A rectangle by its edges, as by its place and size.
            let (x, y, w, h) = r.to_panel((1300, 500, 280, 80), W, H);
            let e = r.edges((1300, 500, 1580, 580), W, H);
            assert_eq!(
                e,
                (
                    i64::from(x),
                    i64::from(y),
                    i64::from(x + w),
                    i64::from(y + h)
                )
            );
            // One partly off the picture keeps its size.
            let e = r.edges((-10, -20, 30, 40), W, H);
            let (ew, eh) = r.size(40, 60);
            assert_eq!((e.2 - e.0, e.3 - e.1), (i64::from(ew), i64::from(eh)));
            // A step of a pixel right is the step between the two pixels.
            let (a, b) = (r.pixel((5, 7), W, H), r.pixel((6, 7), W, H));
            assert_eq!(r.way((1, 0)), (b.0 - a.0, b.1 - a.1));
            let c = r.pixel((5, 8), W, H);
            assert_eq!(r.way((0, 1)), (c.0 - a.0, c.1 - a.1));
            assert_eq!(r.back().way(r.way((3, -4))), (3, -4));
        }
        assert_eq!(Rotate::Right.back(), Rotate::Left);
        assert_eq!(Rotate::None.back(), Rotate::None);
    }

    #[test]
    fn a_touch_on_the_panel_lands_where_the_screens_drew_it() {
        const S: u16 = 10_000;
        assert_eq!(Rotate::None.touch(1234, 5678, S), (1234, 5678));
        // The panel's corners, clockwise: its top right is the screens'
        // top left.
        assert_eq!(Rotate::Right.touch(S, 0, S), (0, 0));
        assert_eq!(Rotate::Right.touch(S, S, S), (S, 0));
        assert_eq!(Rotate::Right.touch(0, 0, S), (0, S));
        assert_eq!(Rotate::Right.touch(0, S, S), (S, S));
        // The other way: its bottom left is.
        assert_eq!(Rotate::Left.touch(0, S, S), (0, 0));
        assert_eq!(Rotate::Left.touch(0, 0, S), (S, 0));
        assert_eq!(Rotate::Left.touch(S, S, S), (0, S));
        assert_eq!(Rotate::Left.touch(S, 0, S), (S, S));
        // The same rule as the drawing: the middle of a pixel of the
        // screens, found on the panel, is touched back on that pixel.
        for r in [Rotate::Right, Rotate::Left] {
            for (x, y) in [(0, 0), (W - 1, 0), (0, H - 1), (W - 1, H - 1), (1234, 77)] {
                let (px, py, _, _) = r.to_panel((x, y, 1, 1), W, H);
                let (pw, ph) = r.size(W, H);
                let norm = |v: u32, size: u32| ((2 * v + 1) * u32::from(S) / (2 * size)) as u16;
                let (tx, ty) = r.touch(norm(px, pw), norm(py, ph), S);
                let back = |t: u16, size: u32| u32::from(t) * size / u32::from(S);
                assert_eq!((back(tx, W), back(ty, H)), (x, y), "{r:?} {x},{y}");
            }
        }
        // A value past the scale does not wrap.
        assert_eq!(Rotate::Right.touch(S + 5, 0, S), (0, 0));
    }
}
