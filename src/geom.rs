//! Integer planar geometry shared by the board model, router and DRC.
//!
//! Coordinates are board units (DSN units multiplied by the file resolution).
//! Distances are compared with exact integer arithmetic; floating point is
//! only used to format human-readable numbers.

/// A point in board coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Point {
    /// X coordinate.
    pub x: i64,
    /// Y coordinate.
    pub y: i64,
}

impl Point {
    /// Creates a point.
    #[must_use]
    pub const fn new(x: i64, y: i64) -> Self {
        Self { x, y }
    }

    /// Squared Euclidean distance to another point.
    #[must_use]
    pub const fn distance_sq(self, other: Self) -> i128 {
        let dx = (self.x - other.x) as i128;
        let dy = (self.y - other.y) as i128;
        dx * dx + dy * dy
    }
}

/// An axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BBox {
    /// Lower-left corner.
    pub min: Point,
    /// Upper-right corner.
    pub max: Point,
}

impl BBox {
    /// Creates a box from two opposite corners.
    #[must_use]
    pub const fn new(a: Point, b: Point) -> Self {
        Self {
            min: Point::new(
                if a.x < b.x { a.x } else { b.x },
                if a.y < b.y { a.y } else { b.y },
            ),
            max: Point::new(
                if a.x > b.x { a.x } else { b.x },
                if a.y > b.y { a.y } else { b.y },
            ),
        }
    }

    /// Returns a box expanded by `margin` on every side.
    #[must_use]
    pub const fn expanded(self, margin: i64) -> Self {
        Self {
            min: Point::new(self.min.x - margin, self.min.y - margin),
            max: Point::new(self.max.x + margin, self.max.y + margin),
        }
    }

    /// Returns true when two boxes overlap or touch.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
    }

    /// Returns the smallest box containing both inputs.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self {
            min: Point::new(
                if self.min.x < other.min.x {
                    self.min.x
                } else {
                    other.min.x
                },
                if self.min.y < other.min.y {
                    self.min.y
                } else {
                    other.min.y
                },
            ),
            max: Point::new(
                if self.max.x > other.max.x {
                    self.max.x
                } else {
                    other.max.x
                },
                if self.max.y > other.max.y {
                    self.max.y
                } else {
                    other.max.y
                },
            ),
        }
    }
}

/// A copper shape on one board layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    /// A filled circle.
    Circle {
        /// Circle center.
        center: Point,
        /// Circle radius.
        radius: i64,
    },
    /// A filled polygon (a rectangle is stored as four vertices).
    Polygon {
        /// Polygon vertices in order.
        points: Vec<Point>,
    },
    /// A stroked polyline with a round radius.
    Path {
        /// Polyline centerline.
        points: Vec<Point>,
        /// Stroke radius.
        radius: i64,
    },
}

impl Shape {
    /// Returns the bounding box of the raw shape.
    #[must_use]
    pub fn bbox(&self) -> BBox {
        match self {
            Self::Circle { center, radius } => BBox::new(
                Point::new(center.x - radius, center.y - radius),
                Point::new(center.x + radius, center.y + radius),
            ),
            Self::Polygon { points } | Self::Path { points, .. } => {
                let Some(first) = points.first() else {
                    return BBox::new(Point::new(0, 0), Point::new(0, 0));
                };
                let mut bbox = BBox::new(*first, *first);
                for &point in points.iter().skip(1) {
                    bbox = bbox.union(BBox::new(point, point));
                }
                if let Self::Path { radius, .. } = self {
                    bbox.expanded(*radius)
                } else {
                    bbox
                }
            }
        }
    }

    /// Returns true when `point` is covered by the copper.
    #[must_use]
    pub fn contains_point(&self, point: Point) -> bool {
        match self {
            Self::Circle { center, radius } => {
                point.distance_sq(*center) <= i128::from(*radius) * i128::from(*radius)
            }
            Self::Polygon { points } => point_in_polygon(point, points),
            Self::Path { points, radius } => points.windows(2).any(|pair| {
                let (Some(&a), Some(&b)) = (pair.first(), pair.get(1)) else {
                    return false;
                };
                point_segment_within(point, a, b, *radius)
            }),
        }
    }

    /// Returns true when `point` is covered after inflating the shape by
    /// `inflate` board units.
    #[must_use]
    pub fn contains_inflated(&self, point: Point, inflate: i64) -> bool {
        match self {
            Self::Circle { center, radius } => {
                let reach = *radius + inflate;
                if reach < 0 {
                    return false;
                }
                point.distance_sq(*center) <= i128::from(reach) * i128::from(reach)
            }
            Self::Polygon { points } => {
                if point_in_polygon(point, points) {
                    return true;
                }
                if inflate <= 0 {
                    return false;
                }
                polygon_edges(points).any(|(a, b)| point_segment_within(point, a, b, inflate))
            }
            Self::Path { points, radius } => {
                let reach = *radius + inflate;
                if reach < 0 {
                    return false;
                }
                points.windows(2).any(|pair| {
                    let (Some(&a), Some(&b)) = (pair.first(), pair.get(1)) else {
                        return false;
                    };
                    point_segment_within(point, a, b, reach)
                })
            }
        }
    }

    /// Returns true when two shapes overlap or are closer than `clearance`.
    ///
    /// A positive clearance is a minimum: copper whose edge gap is exactly
    /// `clearance` is legal. Zero clearance still treats touching copper as a
    /// violation, as required for foreign-net overlap and same-net pad checks.
    #[must_use]
    pub fn violates(&self, other: &Self, clearance: i64) -> bool {
        let strict = clearance > 0;
        if clearance >= 0 && !self.bbox().expanded(clearance).intersects(other.bbox()) {
            return false;
        }
        match (self, other) {
            (
                Self::Circle {
                    center: first_center,
                    radius: first_radius,
                },
                Self::Circle {
                    center: second_center,
                    radius: second_radius,
                },
            ) => {
                let reach = *first_radius + *second_radius + clearance;
                if reach < 0 {
                    return false;
                }
                let distance_sq = first_center.distance_sq(*second_center);
                let reach_sq = i128::from(reach) * i128::from(reach);
                if strict {
                    distance_sq < reach_sq
                } else {
                    distance_sq <= reach_sq
                }
            }
            (Self::Circle { center, radius }, Self::Polygon { points })
            | (Self::Polygon { points }, Self::Circle { center, radius }) => {
                circle_polygon_violates(*center, *radius, points, clearance, strict)
            }
            (
                Self::Circle { center, radius },
                Self::Path {
                    points,
                    radius: path_radius,
                },
            )
            | (
                Self::Path {
                    points,
                    radius: path_radius,
                },
                Self::Circle { center, radius },
            ) => {
                let reach = *radius + *path_radius + clearance;
                if reach < 0 {
                    return false;
                }
                path_within(points, *center, reach, strict)
            }
            (Self::Polygon { points: first }, Self::Polygon { points: second }) => {
                polygon_polygon_violates(first, second, clearance, strict)
            }
            (
                Self::Polygon { points },
                Self::Path {
                    points: path,
                    radius,
                },
            )
            | (
                Self::Path {
                    points: path,
                    radius,
                },
                Self::Polygon { points },
            ) => {
                if path.iter().any(|&point| point_in_polygon(point, points)) {
                    return true;
                }
                let reach = *radius + clearance;
                polygon_path_within(points, path, reach, strict)
            }
            (
                Self::Path {
                    points: first,
                    radius: first_radius,
                },
                Self::Path {
                    points: second,
                    radius: second_radius,
                },
            ) => {
                let reach = *first_radius + *second_radius + clearance;
                if reach < 0 {
                    return false;
                }
                paths_within(first, second, reach, strict)
            }
        }
    }

    /// Returns the center used when reporting a violation.
    #[must_use]
    pub fn report_center(&self) -> Point {
        match self {
            Self::Circle { center, .. } => *center,
            Self::Polygon { .. } | Self::Path { .. } => {
                let bbox = self.bbox();
                Point::new(
                    bbox.min.x + (bbox.max.x - bbox.min.x) / 2,
                    bbox.min.y + (bbox.max.y - bbox.min.y) / 2,
                )
            }
        }
    }
}

/// Returns true when two segments are closer than `threshold`.
#[must_use]
pub fn segments_within(
    first_start: Point,
    first_end: Point,
    second_start: Point,
    second_end: Point,
    threshold: i64,
) -> bool {
    segments_within_mode(
        first_start,
        first_end,
        second_start,
        second_end,
        threshold,
        false,
    )
}

fn segments_within_mode(
    first_start: Point,
    first_end: Point,
    second_start: Point,
    second_end: Point,
    threshold: i64,
    strict: bool,
) -> bool {
    if segments_intersect(first_start, first_end, second_start, second_end) {
        return true;
    }
    if threshold < 0 {
        return false;
    }
    point_segment_within_mode(first_start, second_start, second_end, threshold, strict)
        || point_segment_within_mode(first_end, second_start, second_end, threshold, strict)
        || point_segment_within_mode(second_start, first_start, first_end, threshold, strict)
        || point_segment_within_mode(second_end, first_start, first_end, threshold, strict)
}

/// Returns true when `point` is within `threshold` of segment `start..end`.
#[must_use]
pub fn point_segment_within(point: Point, start: Point, end: Point, threshold: i64) -> bool {
    point_segment_within_mode(point, start, end, threshold, false)
}

fn point_segment_within_mode(
    point: Point,
    start: Point,
    end: Point,
    threshold: i64,
    strict: bool,
) -> bool {
    if threshold < 0 {
        return false;
    }
    let threshold_sq = i128::from(threshold) * i128::from(threshold);
    let vx = i128::from(end.x - start.x);
    let vy = i128::from(end.y - start.y);
    let wx = i128::from(point.x - start.x);
    let wy = i128::from(point.y - start.y);
    let length_sq = vx * vx + vy * vy;
    if length_sq == 0 {
        return within_sq(wx * wx + wy * wy, threshold_sq, strict);
    }
    let projection = wx * vx + wy * vy;
    if projection <= 0 {
        return within_sq(wx * wx + wy * wy, threshold_sq, strict);
    }
    if projection >= length_sq {
        let dx = i128::from(point.x - end.x);
        let dy = i128::from(point.y - end.y);
        return within_sq(dx * dx + dy * dy, threshold_sq, strict);
    }
    let cross = vx * wy - vy * wx;
    within_sq(cross * cross, threshold_sq * length_sq, strict)
}

const fn within_sq(value: i128, threshold_sq: i128, strict: bool) -> bool {
    if strict {
        value < threshold_sq
    } else {
        value <= threshold_sq
    }
}

/// Returns true when the point is inside or on the polygon boundary.
#[must_use]
pub fn point_in_polygon(point: Point, polygon: &[Point]) -> bool {
    if polygon.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = polygon[polygon.len() - 1];
    for &current in polygon {
        let crosses = (current.y > point.y) != (previous.y > point.y);
        if crosses {
            let dy = i128::from(current.y - previous.y);
            let dx = i128::from(current.x - previous.x);
            let px = i128::from(point.x - previous.x);
            let py = i128::from(point.y - previous.y);
            let side = px * dy - py * dx;
            if (dy > 0 && side > 0) || (dy < 0 && side < 0) {
                inside = !inside;
            }
        }
        previous = current;
    }
    inside
}

/// Rotates a point around the origin by `degrees` (counter-clockwise).
#[must_use]
pub fn rotate_point(point: Point, degrees: f64) -> Point {
    let angle = degrees.rem_euclid(360.0);
    let quarter = angle / 90.0;
    let rounded = quarter.round();
    if (quarter - rounded).abs() < 1e-9 {
        if (rounded - 0.0).abs() < 1e-9 {
            return point;
        }
        if (rounded - 1.0).abs() < 1e-9 {
            return Point::new(-point.y, point.x);
        }
        if (rounded - 2.0).abs() < 1e-9 {
            return Point::new(-point.x, -point.y);
        }
        return Point::new(point.y, -point.x);
    }
    let radians = angle.to_radians();
    let (sin, cos) = radians.sin_cos();
    let x = i64_to_f64(point.x);
    let y = i64_to_f64(point.y);
    let rotated_x = x.mul_add(cos, -y * sin);
    let rotated_y = x.mul_add(sin, y * cos);
    Point::new(round_to_i64(rotated_x), round_to_i64(rotated_y))
}

fn circle_polygon_violates(
    center: Point,
    radius: i64,
    polygon: &[Point],
    clearance: i64,
    strict: bool,
) -> bool {
    if point_in_polygon(center, polygon) {
        return true;
    }
    let reach = radius + clearance;
    if reach < 0 {
        return false;
    }
    polygon_edges(polygon).any(|(a, b)| point_segment_within_mode(center, a, b, reach, strict))
}

fn polygon_polygon_violates(
    first: &[Point],
    second: &[Point],
    clearance: i64,
    strict: bool,
) -> bool {
    if first.iter().any(|&point| point_in_polygon(point, second))
        || second.iter().any(|&point| point_in_polygon(point, first))
    {
        return true;
    }
    for (first_start, first_end) in polygon_edges(first) {
        for (second_start, second_end) in polygon_edges(second) {
            if segments_within_mode(
                first_start,
                first_end,
                second_start,
                second_end,
                clearance,
                strict,
            ) {
                return true;
            }
        }
    }
    false
}

fn polygon_path_within(polygon: &[Point], path: &[Point], threshold: i64, strict: bool) -> bool {
    for (polygon_start, polygon_end) in polygon_edges(polygon) {
        for path_pair in path.windows(2) {
            let (Some(&path_start), Some(&path_end)) = (path_pair.first(), path_pair.get(1)) else {
                continue;
            };
            if segments_within_mode(
                polygon_start,
                polygon_end,
                path_start,
                path_end,
                threshold,
                strict,
            ) {
                return true;
            }
        }
    }
    false
}

/// Iterates over the closed edges of a polygon.
pub fn polygon_edges(points: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    points
        .iter()
        .copied()
        .zip(points.iter().copied().cycle().skip(1))
}

fn paths_within(first: &[Point], second: &[Point], threshold: i64, strict: bool) -> bool {
    for first_pair in first.windows(2) {
        let (Some(&first_start), Some(&first_end)) = (first_pair.first(), first_pair.get(1)) else {
            continue;
        };
        for second_pair in second.windows(2) {
            let (Some(&second_start), Some(&second_end)) =
                (second_pair.first(), second_pair.get(1))
            else {
                continue;
            };
            if segments_within_mode(
                first_start,
                first_end,
                second_start,
                second_end,
                threshold,
                strict,
            ) {
                return true;
            }
        }
    }
    false
}

fn path_within(path: &[Point], point: Point, threshold: i64, strict: bool) -> bool {
    path.windows(2).any(|pair| {
        let (Some(&a), Some(&b)) = (pair.first(), pair.get(1)) else {
            return false;
        };
        point_segment_within_mode(point, a, b, threshold, strict)
    })
}

/// Returns true when two closed line segments intersect or touch.
#[must_use]
pub fn segments_intersect(
    first_start: Point,
    first_end: Point,
    second_start: Point,
    second_end: Point,
) -> bool {
    let first_side = orientation(first_start, first_end, second_start);
    let second_side = orientation(first_start, first_end, second_end);
    let third_side = orientation(second_start, second_end, first_start);
    let fourth_side = orientation(second_start, second_end, first_end);
    if opposite_signs(first_side, second_side) && opposite_signs(third_side, fourth_side) {
        return true;
    }
    (first_side == 0 && on_segment(first_start, first_end, second_start))
        || (second_side == 0 && on_segment(first_start, first_end, second_end))
        || (third_side == 0 && on_segment(second_start, second_end, first_start))
        || (fourth_side == 0 && on_segment(second_start, second_end, first_end))
}

fn orientation(start: Point, end: Point, point: Point) -> i128 {
    i128::from(end.x - start.x) * i128::from(point.y - start.y)
        - i128::from(end.y - start.y) * i128::from(point.x - start.x)
}

const fn opposite_signs(first: i128, second: i128) -> bool {
    (first > 0 && second < 0) || (first < 0 && second > 0)
}

fn on_segment(start: Point, end: Point, point: Point) -> bool {
    point.x >= start.x.min(end.x)
        && point.x <= start.x.max(end.x)
        && point.y >= start.y.min(end.y)
        && point.y <= start.y.max(end.y)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "board coordinates are bounded well below 2^53"
)]
fn i64_to_f64(value: i64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "rotated coordinates are rounded to board units and fit in i64"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}

#[cfg(test)]
mod tests {
    use super::{
        BBox, Point, Shape, point_in_polygon, point_segment_within, rotate_point, segments_within,
    };

    #[test]
    fn point_in_square() {
        let square = [
            Point::new(0, 0),
            Point::new(10, 0),
            Point::new(10, 10),
            Point::new(0, 10),
        ];
        assert!(point_in_polygon(Point::new(5, 5), &square));
        assert!(!point_in_polygon(Point::new(15, 5), &square));
    }

    #[test]
    fn segment_distance_uses_exact_arithmetic() {
        let start = Point::new(0, 0);
        let end = Point::new(10, 0);
        assert!(point_segment_within(Point::new(5, 3), start, end, 3));
        assert!(!point_segment_within(Point::new(5, 4), start, end, 3));
        assert!(segments_within(
            start,
            end,
            Point::new(5, 3),
            Point::new(5, 9),
            3
        ));
    }

    #[test]
    fn circle_and_polygon_clearance() {
        let circle = Shape::Circle {
            center: Point::new(0, 0),
            radius: 5,
        };
        let rectangle = Shape::Polygon {
            points: vec![
                Point::new(9, -5),
                Point::new(20, -5),
                Point::new(20, 5),
                Point::new(9, 5),
            ],
        };
        assert!(!circle.violates(&rectangle, 4));
        assert!(circle.violates(&rectangle, 5));
        assert!(!circle.violates(&rectangle, 3));
        let touching = Shape::Polygon {
            points: vec![
                Point::new(5, -5),
                Point::new(20, -5),
                Point::new(20, 5),
                Point::new(5, 5),
            ],
        };
        assert!(circle.violates(&touching, 0));
    }

    #[test]
    fn rotation_matches_quarter_turns() {
        let point = Point::new(10, 0);
        assert_eq!(rotate_point(point, 90.0), Point::new(0, 10));
        assert_eq!(rotate_point(point, 180.0), Point::new(-10, 0));
        assert_eq!(rotate_point(point, 270.0), Point::new(0, -10));
    }

    #[test]
    fn bbox_union_and_expand() {
        let first = BBox::new(Point::new(0, 0), Point::new(1, 1));
        let second = BBox::new(Point::new(2, 2), Point::new(3, 3));
        let union = first.union(second);
        assert_eq!(union.min, Point::new(0, 0));
        assert_eq!(union.max, Point::new(3, 3));
        assert_eq!(union.expanded(1).min, Point::new(-1, -1));
        assert!(union.intersects(BBox::new(Point::new(2, 2), Point::new(4, 4))));
        assert!(!union.intersects(BBox::new(Point::new(4, 4), Point::new(5, 5))));
    }
}
