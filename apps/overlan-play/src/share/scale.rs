//! Smaller pictures, for the lighter stream and for slow connections.
//!
//! A weak PC cannot decode 1080p in time, and the host rarely has room for
//! two encoders at that size: the lighter stream's pictures fit 1280x720.
//! Every pixel of the source counts by the area it covers, so thin lines and
//! text keep an even weight.

use crate::libretro::host::Frame;

/// The lighter stream's pictures fit this.
pub(crate) const LIGHT: (u32, u32) = (1280, 720);
/// Those for a connection that carries very little fit this.
pub(crate) const SMALL: (u32, u32) = (960, 540);

/// The size a `width` x `height` picture has when it has to fit `most`: its
/// own when it does (less an odd row or column, as every encoder cuts it),
/// else the largest of the same shape that does, in even numbers.
pub(crate) fn fitted(width: u32, height: u32, most: (u32, u32)) -> (u32, u32) {
    let (width, height) = (width & !1, height & !1);
    if width <= most.0 && height <= most.1 {
        return (width, height);
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let (most_w, most_h) = (u64::from(most.0), u64::from(most.1));
    // The side that is over by more decides.
    let (w, h) = if w * most_h >= h * most_w {
        (most_w, (h * most_w + w / 2) / w)
    } else {
        ((w * most_h + h / 2) / h, most_h)
    };
    let even = |side: u64| u32::try_from(side & !1).unwrap_or(2).max(2);
    (even(w), even(h))
}

/// Scales `frame` down into `out` to fit `most`; `false` when it goes as it
/// is (it fits, or its pixels are not all there).
pub(crate) fn fit(frame: &Frame, most: (u32, u32), out: &mut Frame) -> bool {
    let (width, height) = fitted(frame.width, frame.height, most);
    let source = (frame.width as usize, frame.height as usize);
    if (width, height) == (frame.width & !1, frame.height & !1) || frame.pixels.len() < source.0 * source.1 {
        return false;
    }
    out.width = width;
    out.height = height;
    // Halved first while it is at least twice as big, so that what is left
    // is a step between one and two, where a pixel covers three at most.
    let mut halved = Vec::new();
    let mut size = source;
    let (width, height) = (width as usize, height as usize);
    while size.0 >= width * 2 && size.1 >= height * 2 {
        let from = if halved.is_empty() { &frame.pixels } else { &halved };
        let smaller = halve(from, size);
        halved = smaller;
        size = (size.0 / 2, size.1 / 2);
    }
    if size == (width, height) {
        out.pixels = halved;
        return true;
    }
    let from = if halved.is_empty() { &frame.pixels } else { &halved };
    shrink(from, size, (width, height), &mut out.pixels);
    true
}

/// The two halves of a pixel's channels, each with room above it to add up
/// weighted values: red and blue, and green.
const RED_BLUE: u32 = 0x00ff_00ff;
const GREEN: u32 = 0x0000_ff00;

/// Averages every two by two pixels into one.
fn halve(from: &[u32], size: (usize, usize)) -> Vec<u32> {
    let mut out = Vec::with_capacity((size.0 / 2) * (size.1 / 2));
    for rows in from.chunks_exact(size.0 * 2).take(size.1 / 2) {
        let (top, bottom) = rows.split_at(size.0);
        out.extend(
            top.as_chunks::<2>()
                .0
                .iter()
                .zip(bottom.as_chunks::<2>().0)
                .map(|(&[a, b], &[c, d])| {
                    let sum = |mask: u32| (a & mask) + (b & mask) + (c & mask) + (d & mask);
                    ((sum(RED_BLUE) + 0x0002_0002) >> 2) & RED_BLUE | ((sum(GREEN) + 0x200) >> 2) & GREEN
                }),
        );
    }
    out
}

/// The pixels one output pixel covers: the first, and the weight (of 256) of
/// it and the two after it.
#[derive(Clone, Copy)]
struct Cover {
    first: usize,
    weights: [u32; 3],
}

/// What each of `to` output pixels covers of `from` ones (at most two each).
fn covers(from: usize, to: usize) -> Vec<Cover> {
    (0..to)
        .map(|at| {
            // In steps of 1/to of a source pixel, so everything is whole.
            let (start, end) = (at * from, (at + 1) * from);
            // Three in a row are always read: the last ones move back.
            let first = (start / to).min(from.saturating_sub(3));
            let part = |pixel: usize| {
                let covered = end.min((pixel + 1) * to).saturating_sub(start.max(pixel * to));
                (covered * 256 + from / 2) / from
            };
            let (left, right) = (part(first), part(first + 2));
            // The middle takes what rounding left, so a flat area stays flat.
            #[allow(clippy::cast_possible_truncation)] // at most 256
            let weights = [left, 256 - left - right, right].map(|w| w as u32);
            Cover { first, weights }
        })
        .collect()
}

/// Scales down by a step between one and two both ways.
fn shrink(from: &[u32], size: (usize, usize), to: (usize, usize), out: &mut Vec<u32>) {
    out.resize(to.0 * to.1, 0);
    if size.0 < 3 || size.1 < 3 {
        return;
    }
    if size.0 * 2 == to.0 * 3 && size.1 * 2 == to.1 * 3 {
        return three_to_two(from, size.0, out);
    }
    if size.0 * 3 == to.0 * 4 && size.1 * 3 == to.1 * 4 {
        return four_to_three(from, size.0, out);
    }
    let columns = covers(size.0, to.0);
    // One row, already scaled the other way.
    let mut row = vec![0u32; size.0];
    for (cover, made) in covers(size.1, to.1).iter().zip(out.chunks_exact_mut(to.0)) {
        let line = |n: usize| &from[(cover.first + n) * size.0..][..size.0];
        for (((mixed, &x), &y), &z) in row.iter_mut().zip(line(0)).zip(line(1)).zip(line(2)) {
            *mixed = mix([x, y, z], cover.weights);
        }
        for (pixel, column) in made.iter_mut().zip(&columns) {
            if let Some(&[x, y, z]) = row.get(column.first..column.first + 3) {
                *pixel = mix([x, y, z], column.weights);
            }
        }
    }
}

/// 1080p to 720p: every three pixels become two, both ways. The same sums as
/// [`shrink`] with weights known beforehand, which the compiler turns into
/// vector code three times as quick.
fn three_to_two(from: &[u32], width: usize, out: &mut [u32]) {
    // The outer pixel counts whole, the middle one half.
    let two = |outer: u32, middle: u32| mix([outer, middle, 0], [171, 85, 0]);
    let mut row = vec![0u32; width];
    let to = width / 3 * 2;
    for (lines, made) in from.chunks_exact(width * 3).zip(out.chunks_exact_mut(to * 2)) {
        let (top, rest) = lines.split_at(width);
        let (middle, bottom) = rest.split_at(width);
        for (outer, made) in [top, bottom].into_iter().zip(made.chunks_exact_mut(to)) {
            for ((mixed, &x), &y) in row.iter_mut().zip(outer).zip(middle) {
                *mixed = two(x, y);
            }
            for (pair, &[x, y, z]) in made.as_chunks_mut::<2>().0.iter_mut().zip(row.as_chunks::<3>().0) {
                *pair = [two(x, y), two(z, y)];
            }
        }
    }
}

/// 1440p to 1080p: every four pixels become three, both ways, like
/// [`three_to_two`].
fn four_to_three(from: &[u32], width: usize, out: &mut [u32]) {
    // The outer pixels count three times their neighbour, the inner two alike.
    let outer = |outer: u32, inner: u32| mix([outer, inner, 0], [192, 64, 0]);
    let inner = |a: u32, b: u32| mix([a, b, 0], [128, 128, 0]);
    let mut row = vec![0u32; width];
    let to = width / 4 * 3;
    for (lines, made) in from.chunks_exact(width * 4).zip(out.chunks_exact_mut(to * 3)) {
        let line = |n: usize| &lines[n * width..][..width];
        for (n, made) in made.chunks_exact_mut(to).enumerate() {
            let (first, second) = [(line(0), line(1)), (line(1), line(2)), (line(3), line(2))][n];
            let pairs = row.iter_mut().zip(first).zip(second);
            if n == 1 {
                pairs.for_each(|((mixed, &a), &b)| *mixed = inner(a, b));
            } else {
                pairs.for_each(|((mixed, &a), &b)| *mixed = outer(a, b));
            }
            for (three, &[a, b, c, d]) in made.as_chunks_mut::<3>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                *three = [outer(a, b), inner(b, c), outer(d, c)];
            }
        }
    }
}

/// Three pixels in one by `weights`, which add up to 256.
#[inline(always)]
#[allow(clippy::inline_always)] // vector code needs the weights in sight
#[allow(clippy::many_single_char_names)] // three pixels, three weights
fn mix([x, y, z]: [u32; 3], [a, b, c]: [u32; 3]) -> u32 {
    let green = |pixel: u32| (pixel & GREEN) >> 8;
    let red_blue = (x & RED_BLUE) * a + (y & RED_BLUE) * b + (z & RED_BLUE) * c + 0x0080_0080;
    let green = green(x) * a + green(y) * b + green(z) * c + 0x80;
    ((red_blue >> 8) & RED_BLUE) | (green & GREEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::field_reassign_with_default)] // elsewhere it has more fields
    fn frame(width: u32, height: u32, pixel: impl Fn(u32, u32) -> u32) -> Frame {
        let mut frame = Frame::default();
        frame.width = width;
        frame.height = height;
        frame.pixels = (0..width * height).map(|i| pixel(i % width, i / width)).collect();
        frame
    }

    #[test]
    fn big_pictures_fit_720p_in_their_own_shape_and_small_ones_stay() {
        for ((width, height), want) in [
            ((1920, 1080), (1280, 720)),
            ((2560, 1440), (1280, 720)),
            ((3840, 2160), (1280, 720)),
            ((1440, 1080), (960, 720)),
            ((2560, 1080), (1280, 540)),
            ((720, 1280), (404, 720)),
            ((1366, 768), (1280, 720)),
            ((1280, 720), (1280, 720)),
            ((1281, 721), (1280, 720)),
            ((640, 480), (640, 480)),
            ((161, 145), (160, 144)),
        ] {
            assert_eq!(fitted(width, height, LIGHT), want, "{width}x{height}");
        }
        let mut out = Frame::default();
        assert!(!fit(&frame(640, 480, |_, _| 1), LIGHT, &mut out));
        // Fewer pixels than it says: left for the encoder to refuse.
        let mut short = frame(1920, 1080, |_, _| 1);
        short.pixels.pop();
        assert!(!fit(&short, LIGHT, &mut out));
        // Shapes no screen has do not trip it.
        for (width, height) in [(60_000, 2), (2, 60_000), (1, 5000)] {
            let odd = frame(width, height, |_, _| 7);
            if fit(&odd, LIGHT, &mut out) {
                assert_eq!(out.pixels.len(), (out.width * out.height) as usize);
            }
        }
    }

    #[test]
    fn a_flat_picture_stays_flat_whatever_the_step() {
        for (width, height) in [(1920, 1080), (1366, 768), (2560, 1440), (3000, 1700)] {
            let mut out = Frame::default();
            assert!(fit(&frame(width, height, |_, _| 0x00ff_80fe), LIGHT, &mut out));
            assert!(out.pixels.iter().all(|&p| p == 0x00ff_80fe), "{width}x{height}");
            assert_eq!(out.pixels.len(), (out.width * out.height) as usize);
        }
    }

    #[test]
    fn half_the_size_is_the_exact_average() {
        let mut out = Frame::default();
        let checked = frame(2560, 1440, |x, y| if (x + y) % 2 == 0 { 0x0064_c800 } else { 0 });
        assert!(fit(&checked, LIGHT, &mut out));
        assert!(out.pixels.iter().all(|&p| p == 0x0032_6400));
    }

    #[test]
    fn every_source_line_weighs_the_same_at_1080p() {
        // One bright column in each of the three places a step of 1.5 has.
        for bright in 0..3 {
            let mut out = Frame::default();
            let lines = frame(1920, 1080, |x, _| if x % 3 == bright { 0x00c0_c0c0 } else { 0 });
            assert!(fit(&lines, LIGHT, &mut out));
            let pair = (out.pixels[600] & 255) + (out.pixels[601] & 255);
            assert!((126..=130).contains(&pair), "column {bright}: {pair}");
        }
    }

    #[test]
    fn a_1440p_picture_in_1080p_is_what_the_general_way_makes() {
        const FULL: (u32, u32) = (1920, 1080);
        let source = frame(2560, 1440, |x, y| {
            (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) & 0x00ff_ffff
        });
        let mut quick = Frame::default();
        assert!(fit(&source, FULL, &mut quick));
        assert_eq!((quick.width, quick.height), FULL);
        // One pixel by hand: the three to one weights of both ways.
        let at = |x: usize, y: usize| f64::from(source.pixels[y * 2560 + x] & 255);
        let top = at(400, 800) * 0.75 + at(401, 800) * 0.25;
        let below = at(400, 801) * 0.75 + at(401, 801) * 0.25;
        let made = f64::from(quick.pixels[600 * 1920 + 300] & 255);
        assert!((made - (top * 0.75 + below * 0.25)).abs() <= 1.5, "{made}");
        // The last of the group leans to its last pixel.
        let last = at(403, 803) * 0.75 + at(402, 803) * 0.25;
        let above = at(403, 802) * 0.75 + at(402, 802) * 0.25;
        let made = f64::from(quick.pixels[602 * 1920 + 302] & 255);
        assert!((made - (last * 0.75 + above * 0.25)).abs() <= 1.5, "{made}");
    }

    /// `rustc -O --test` on this file alone, or `cargo test --release`.
    #[test]
    #[ignore = "a measurement"]
    fn scaling_cost() {
        for (from, to) in [((1920, 1080), LIGHT), ((2560, 1440), (1920, 1080))] {
            let source = frame(from.0, from.1, |x, y| {
                x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)
            });
            let mut out = Frame::default();
            let mut times: Vec<f64> = (0..200)
                .map(|_| {
                    let begun = std::time::Instant::now();
                    assert!(fit(std::hint::black_box(&source), to, &mut out));
                    std::hint::black_box(&out);
                    begun.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            times.sort_by(f64::total_cmp);
            eprintln!(
                "{from:?} to {to:?}: median {:.2} ms, worst {:.2} ms",
                times[100], times[199]
            );
        }
    }
}
