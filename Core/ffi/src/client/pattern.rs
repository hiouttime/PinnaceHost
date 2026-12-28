//! How the apps take an unlock pattern drawn with a finger, as an Android device does: nine dots in three rows, each
//! drawn over once. The pattern is the dots' digits, 1 to 9 from the top left, row by row, in the order drawn.

/// How near a dot's middle the finger has to come, with the pad's side as 1: far enough to be easy to hit, and short of
/// the way between two dots on a slant.
const REACH: f64 = 0.35 / 3.0;

/// The pattern once the finger is at `x` and `y`, which run from 0 to 1 over the square pad, with `drawn` drawn so far.
/// A dot that a line passes over is part of it, unless it was already.
#[uniffi::export]
pub fn draw_pattern(drawn: String, x: f64, y: f64) -> String {
    let digit = |row: u8, column: u8| char::from(b'1' + row * 3 + column);
    let nearest = |at: f64| (at * 3.0).clamp(0.0, 2.0) as u8;
    let off = |at: f64| at - (f64::from(nearest(at)) + 0.5) / 3.0;
    let (row, column) = (nearest(y), nearest(x));
    if off(x).hypot(off(y)) > REACH || drawn.contains(digit(row, column)) {
        return drawn;
    }
    let passed = drawn
        .bytes()
        .last()
        .map(|last| ((last - b'1') / 3 + row, (last - b'1') % 3 + column))
        .filter(|(rows, columns)| rows % 2 == 0 && columns % 2 == 0)
        .map(|(rows, columns)| digit(rows / 2, columns / 2))
        .filter(|&passed| !drawn.contains(passed));
    drawn.chars().chain(passed).chain([digit(row, column)]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws through the middles of these dots, with nothing in between, as a fast finger does.
    fn draw(dots: &str) -> String {
        dots.bytes().map(|dot| dot - b'1').fold(String::new(), |drawn, dot| {
            draw_pattern(drawn, (f64::from(dot % 3) + 0.5) / 3.0, (f64::from(dot / 3) + 0.5) / 3.0)
        })
    }

    #[test]
    fn the_dots_are_numbered_by_rows() {
        assert_eq!(draw("14789"), "14789");
        assert_eq!(draw("2684"), "2684");
    }

    #[test]
    fn a_dot_passed_over_is_part_of_the_pattern() {
        assert_eq!(draw("13"), "123");
        assert_eq!(draw("91"), "951");
        assert_eq!(draw("28"), "258");
        // A knight's move passes over none.
        assert_eq!(draw("167"), "167");
    }

    #[test]
    fn each_dot_counts_once() {
        assert_eq!(draw("1121"), "12");
        // Over a dot drawn already, to one that wasn't.
        assert_eq!(draw("5461"), "5461");
        assert_eq!(draw("213"), "213");
    }

    #[test]
    fn only_a_finger_near_a_dot_draws() {
        assert_eq!(draw_pattern(String::new(), 1.0 / 3.0, 1.0 / 3.0), "");
        assert_eq!(draw_pattern("1".into(), 1.0 / 3.0, 1.0 / 6.0), "1");
        assert_eq!(draw_pattern(String::new(), 0.24, 0.1), "1");
        // Off the pad, as when the finger slides out of it.
        assert_eq!(draw_pattern("1".into(), -0.5, 0.5), "1");
        assert_eq!(draw_pattern("1".into(), 0.5, 7.0), "1");
    }
}
