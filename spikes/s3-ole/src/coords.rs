//! Device px (what OLE and `ScreenToClient` give) to logical px (what the toolkit's events and
//! rectangles use).

/// A point in device px from the client area's top-left, as logical px at `scale` (device px
/// per logical px). A scale that is not a positive number counts as 1.
pub fn to_logical(px: (i32, i32), scale: f64) -> (f32, f32) {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    ((f64::from(px.0) / s) as f32, (f64::from(px.1) / s) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divides_by_the_scale() {
        assert_eq!(to_logical((150, 75), 1.5), (100.0, 50.0));
        assert_eq!(to_logical((-30, 0), 1.5), (-20.0, 0.0));
    }

    #[test]
    fn a_bad_scale_is_one() {
        assert_eq!(to_logical((10, 20), 0.0), (10.0, 20.0));
        assert_eq!(to_logical((10, 20), f64::NAN), (10.0, 20.0));
        assert_eq!(to_logical((10, 20), -2.0), (10.0, 20.0));
    }
}
