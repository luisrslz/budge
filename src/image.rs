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

    /// Adds the image `scale` times as large to `target`, shifted by a fraction of a pixel so
    /// that slow movement and growth stay smooth. Rows are `stride` pixels apart.
    ///
    /// Runs for every frame, so rows and columns are scaled one after the other: that takes a
    /// few steps per pixel, no matter how many source pixels it covers.
    pub fn draw(
        &self,
        target: &mut [[u8; 4]],
        stride: usize,
        size: (usize, usize),
        scale: f32,
        offset: (f32, f32),
        opacity: f32,
    ) {
        let columns = shares(size.0, self.width, scale, offset.0);
        let rows = shares(size.1, self.height, scale, offset.1);
        let mut line = vec![[0.0f32; 4]; self.width];
        let mut scaled = vec![[0.0f32; 4]; size.0];
        for shares in rows.chunk_by(|a, b| a.target == b.target) {
            line.fill([0.0; 4]);
            for share in shares {
                let source = &self.pixels[share.source * self.width..][..self.width];
                for (sum, pixel) in line.iter_mut().zip(source) {
                    add(sum, pixel.map(f32::from), share.weight * opacity);
                }
            }
            scaled.fill([0.0; 4]);
            for share in &columns {
                add(&mut scaled[share.target], line[share.source], share.weight);
            }
            let target = &mut target[shares[0].target * stride..][..size.0];
            for (pixel, sum) in target.iter_mut().zip(&scaled) {
                for (t, s) in pixel.iter_mut().zip(sum) {
                    *t = t.saturating_add((s + 0.5) as u8);
                }
            }
        }
    }
}

fn add(sum: &mut [f32; 4], pixel: [f32; 4], weight: f32) {
    for (s, c) in sum.iter_mut().zip(pixel) {
        *s += c * weight;
    }
}

/// How much one source pixel adds to a target pixel in the same row or column.
struct Share {
    target: usize,
    source: usize,
    weight: f32,
}

/// Bilinear scaling in one direction, sorted by target. Outside of the source is nothing.
fn shares(targets: usize, sources: usize, scale: f32, offset: f32) -> Vec<Share> {
    // When shrinking, one target pixel covers several source pixels: average them.
    let n = (1.0 / scale).ceil().clamp(1.0, 8.0) as usize;
    let step = 1.0 / n as f32;
    let mut shares = Vec::with_capacity(targets * n * 2);
    for target in 0..targets {
        for i in 0..n {
            let at = (target as f32 + (i as f32 + 0.5) * step - offset) / scale - 0.5;
            let first = at.floor();
            let second = at - first;
            for (source, weight) in [(first, 1.0 - second), (first + 1.0, second)] {
                if source >= 0.0 && source < sources as f32 && weight > 0.0 {
                    shares.push(Share {
                        target,
                        source: source as usize,
                        weight: weight * step,
                    });
                }
            }
        }
    }
    shares
}

/// Picks an image from a cursor file: the smallest one that is at least `height` pixels high, or
/// else the largest. Returned as Windows expects cursors in resources, with the hotspot in front.
pub fn cursor_resource(file: &[u8], height: usize) -> Option<Vec<u8>> {
    const HEADER: usize = 6;
    const ENTRY: usize = 16;
    const CURSOR: u16 = 2;
    let short = |at: usize| Some(u16::from_le_bytes(file.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    if short(0)? != 0 || short(2)? != CURSOR {
        return None;
    }
    let entry = (0..short(4)?.into())
        .filter_map(|i: usize| {
            file.get(HEADER + i * ENTRY..)?
                .get(..ENTRY)
                .map(|_| HEADER + i * ENTRY)
        })
        .min_by_key(|at| {
            // 0 stands for 256.
            let available = match file[at + 1] {
                0 => 256,
                h => usize::from(h),
            };
            (available < height, available.abs_diff(height))
        })?;
    let (length, start) = (long(entry + 8)? as usize, long(entry + 12)? as usize);
    let image = file.get(start..start.checked_add(length)?)?;
    Some([&file[entry + 4..entry + 8], image].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cursor file whose images consist of a single byte: their height.
    fn cursor_file(heights: &[u8]) -> Vec<u8> {
        let mut file = vec![0, 0, 2, 0, heights.len() as u8, 0];
        for (i, h) in heights.iter().enumerate() {
            let start = (6 + 16 * heights.len() + i) as u32;
            file.extend([*h, *h, 0, 0, h / 4, 0, h / 8, 0, 1, 0, 0, 0]);
            file.extend(start.to_le_bytes());
        }
        file.extend(heights);
        file
    }

    #[test]
    fn best_image_of_a_cursor_file() {
        let file = cursor_file(&[240, 32, 128, 0, 48]);
        let picked = |height| cursor_resource(&file, height).unwrap();
        assert_eq!(picked(48), [12, 0, 6, 0, 48]);
        assert_eq!(picked(100), [32, 0, 16, 0, 128]);
        assert_eq!(picked(192), [60, 0, 30, 0, 240]);
        // 256 pixels are stored as 0.
        assert_eq!(picked(250), [0; 5]);
        assert_eq!(picked(640), [0; 5]);
    }

    #[test]
    fn broken_cursor_files_are_refused() {
        let file = cursor_file(&[32, 48]);
        for length in 0..file.len() - 1 {
            assert_eq!(cursor_resource(&file[..length], 48), None, "{length}");
        }
        assert_eq!(cursor_resource(b"RIFF....ACON", 48), None);
        assert_eq!(cursor_resource(&cursor_file(&[]), 48), None);
    }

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
