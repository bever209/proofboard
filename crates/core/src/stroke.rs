//! Compact stroke encoding. Points are quantized to 1/4 px and stored as
//! deltas from the previous point, so the varint encoding used on the wire
//! spends one byte on most coordinates instead of a 4-byte float (or ~8
//! characters of JSON).

pub const QUANT: f32 = 4.0;

/// Interleaved absolute `[x0, y0, x1, y1, ...]` (relative to the stroke's
/// origin) to quantized deltas.
pub fn encode_points(abs: &[f32]) -> Vec<i32> {
    let mut out = Vec::with_capacity(abs.len());
    let (mut px, mut py) = (0i32, 0i32);
    for p in abs.as_chunks::<2>().0 {
        let (x, y) = ((p[0] * QUANT).round() as i32, (p[1] * QUANT).round() as i32);
        out.push(x - px);
        out.push(y - py);
        px = x;
        py = y;
    }
    out
}

pub fn decode_points(deltas: &[i32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(deltas.len());
    let (mut x, mut y) = (0i32, 0i32);
    for d in deltas.as_chunks::<2>().0 {
        x += d[0];
        y += d[1];
        out.push(x as f32 / QUANT);
        out.push(y as f32 / QUANT);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_within_quantum() {
        let pts = [0.0, 0.0, 10.3, -4.1, 10.9, -3.2, 250.0, 125.13];
        let back = decode_points(&encode_points(&pts));
        for (a, b) in pts.iter().zip(&back) {
            assert!((a - b).abs() <= 0.5 / QUANT, "{a} vs {b}");
        }
    }
}
