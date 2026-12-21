//! Scaling of the cursor image. Pixels are premultiplied BGRA, as layered windows expect them.

#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[u8; 4]>,
}

impl Image {
    /// From the color bitmap and the mask of a cursor. Also returns the pixels that invert the
    /// screen behind them.
    pub fn from_color(mut color: Self, mask: &Self) -> (Self, Vec<usize>) {
        let mut inverted = Vec::new();
        if color.pixels.iter().any(|p| p[3] != 0) {
            color.premultiply();
        } else {
            // Older cursors have no transparency of their own, only a mask.
            for (i, (p, m)) in color.pixels.iter_mut().zip(&mask.pixels).enumerate() {
                if m[0] == 0 {
                    p[3] = 255;
                } else {
                    if p[..3] != [0; 3] {
                        inverted.push(i);
                    }
                    *p = [0; 4];
                }
            }
        }
        (color, inverted)
    }

    /// From the two masks of a cursor without colors, one above the other: the first one keeps
    /// the screen, the second one inverts it.
    pub fn from_masks(masks: &Self) -> (Self, Vec<usize>) {
        let height = masks.height / 2;
        let (keep, invert) = masks.pixels.split_at(masks.width * height);
        let mut inverted = Vec::new();
        let pixels = keep
            .iter()
            .zip(invert)
            .enumerate()
            .map(|(i, (keep, invert))| match (keep[0] != 0, invert[0] != 0) {
                (false, false) => [0, 0, 0, 255],
                (false, true) => [255; 4],
                (true, false) => [0; 4],
                (true, true) => {
                    inverted.push(i);
                    [0; 4]
                }
            })
            .collect();
        let image = Self {
            width: masks.width,
            height,
            pixels,
        };
        (image, inverted)
    }

    /// Median of each channel, which ignores a few letters on a page.
    pub fn usual_color(&self) -> [u8; 3] {
        [0, 1, 2].map(|channel| {
            let mut values: Vec<u8> = self.pixels.iter().map(|p| p[channel]).collect();
            values.sort_unstable();
            values.get(values.len() / 2).copied().unwrap_or(0)
        })
    }

    fn premultiply(&mut self) {
        for p in &mut self.pixels {
            let a = u16::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }

    fn get(&self, x: i32, y: i32) -> [f32; 4] {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return [0.0; 4];
        }
        self.pixels[y as usize * self.width + x as usize].map(f32::from)
    }

    fn bilinear(&self, x: f32, y: f32) -> [f32; 4] {
        let (x, y) = (x - 0.5, y - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let corners = [
            (self.get(x0, y0), (1.0 - fx) * (1.0 - fy)),
            (self.get(x0 + 1, y0), fx * (1.0 - fy)),
            (self.get(x0, y0 + 1), (1.0 - fx) * fy),
            (self.get(x0 + 1, y0 + 1), fx * fy),
        ];
        let mut sum = [0.0; 4];
        for (pixel, weight) in corners {
            for (s, c) in sum.iter_mut().zip(pixel) {
                *s += c * weight;
            }
        }
        sum
    }

    /// Adds the image `scale` times as large to `target`, shifted by a fraction of a pixel so
    /// that slow movement and growth stay smooth. Rows are `stride` pixels apart.
    pub fn draw(
        &self,
        target: &mut [[u8; 4]],
        stride: usize,
        size: (usize, usize),
        scale: f32,
        offset: (f32, f32),
        opacity: f32,
    ) {
        // When shrinking, one target pixel covers several source pixels: average them.
        let n = (1.0 / scale).ceil().clamp(1.0, 8.0) as usize;
        let step = 1.0 / n as f32;
        for y in 0..size.1 {
            for x in 0..size.0 {
                let mut sum = [0.0f32; 4];
                for sy in 0..n {
                    for sx in 0..n {
                        let u = (x as f32 + (sx as f32 + 0.5) * step - offset.0) / scale;
                        let v = (y as f32 + (sy as f32 + 0.5) * step - offset.1) / scale;
                        for (s, c) in sum.iter_mut().zip(self.bilinear(u, v)) {
                            *s += c;
                        }
                    }
                }
                let count = (n * n) as f32;
                for (t, s) in target[y * stride + x].iter_mut().zip(sum) {
                    *t = t.saturating_add((s / count * opacity + 0.5) as u8);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white(size: usize) -> Image {
        Image {
            width: size,
            height: size,
            pixels: vec![[255; 4]; size * size],
        }
    }

    #[test]
    fn same_size_is_unchanged() {
        let pixels: Vec<[u8; 4]> = (0..16).map(|i| [i, i * 2, i * 3, 255]).collect();
        let image = Image {
            width: 4,
            height: 4,
            pixels,
        };
        let mut out = vec![[0; 4]; 16];
        image.draw(&mut out, 4, (4, 4), 1.0, (0.0, 0.0), 1.0);
        assert_eq!(out, image.pixels);
    }

    #[test]
    fn scaling_keeps_inner_color_and_leaves_outside_empty() {
        for (scale, inside) in [(4.0, 32), (0.25, 2)] {
            let mut out = vec![[0; 4]; 40 * 40];
            white(8).draw(&mut out, 40, (40, 40), scale, (0.0, 0.0), 1.0);
            assert_eq!(out[(inside / 2) * 40 + inside / 2], [255; 4], "{scale}");
            assert_eq!(out[39 * 40 + 39], [0; 4], "{scale}");
        }
    }

    #[test]
    fn two_halves_make_a_whole() {
        let mut out = vec![[0; 4]; 64];
        for opacity in [0.25, 0.75] {
            white(8).draw(&mut out, 8, (8, 8), 1.0, (0.0, 0.0), opacity);
        }
        assert_eq!(out, white(8).pixels);
    }

    #[test]
    fn cursors_without_transparency() {
        const ON: [u8; 4] = [255, 255, 255, 0];
        const OFF: [u8; 4] = [0; 4];
        let row = |pixels: &[[u8; 4]], height| Image {
            width: 4,
            height,
            pixels: pixels.to_vec(),
        };
        let (image, inverted) = Image::from_masks(&row(&[OFF, OFF, ON, ON, OFF, ON, OFF, ON], 2));
        assert_eq!(image.pixels, [[0, 0, 0, 255], [255; 4], OFF, OFF]);
        assert_eq!((image.height, inverted), (1, vec![3]));

        let color = row(&[[1, 2, 3, 0], OFF, OFF, ON], 1);
        let (image, inverted) = Image::from_color(color, &row(&[OFF, OFF, ON, ON], 1));
        assert_eq!(image.pixels, [[1, 2, 3, 255], [0, 0, 0, 255], OFF, OFF]);
        assert_eq!(inverted, [3]);
    }

    #[test]
    fn premultiply() {
        let mut image = Image {
            width: 1,
            height: 1,
            pixels: vec![[200, 100, 0, 128]],
        };
        image.premultiply();
        assert_eq!(image.pixels[0], [100, 50, 0, 128]);
    }
}
