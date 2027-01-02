//! Geometry-based detection of ball-grid-array (BGA) pad fields.
//!
//! The detector is purely geometric: it groups single-layer SMD pads by
//! component and accepts a group only when the pads form a regular row/column
//! lattice with interior pads (a BGA-like array). Component names, image names
//! and net names are never inspected, so arbitrary reference designators and
//! library conventions cannot trigger or hide detection.
//!
//! The result carries the detected rows, columns, pitches, grid centre and each
//! pad's ring index (0 = outermost ring). The BGA escape planner in
//! [`crate::router`] uses the ring index to process outer-ring pads first and
//! the grid centre to direct via placement radially outward.

use std::collections::BTreeMap;

use crate::geom::Point;
use crate::model::Board;

/// Minimum single-layer SMD pads for a component to count as a BGA-like array.
pub const DEFAULT_BGA_MIN_PADS: usize = 16;
/// Minimum distinct grid rows in a detected array.
pub const BGA_MIN_ROWS: usize = 3;
/// Minimum distinct grid columns in a detected array.
pub const BGA_MIN_COLS: usize = 3;
/// Minimum fraction of detected grid sites that must carry a pad.
const MIN_GRID_OCCUPANCY: f64 = 0.25;
/// Maximum relative deviation of a grid gap from an integer multiple of pitch.
const MAX_PITCH_DEVIATION: f64 = 0.2;
/// Maximum relative difference between x and y pitch for a square-ish array.
const MAX_PITCH_RATIO: f64 = 1.5;

/// User-facing BGA escape policy (`--router.bga_escape`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BgaEscapeMode {
    /// Detect BGA-like arrays geometrically and escape only those components.
    Auto,
    /// Escape every component that has at least `bga_escape_min_pads` SMD pads
    /// on one layer, even when the pads do not form a regular lattice.
    On,
    /// Disable the geometry-based BGA escape stage (default; opt-in).
    #[default]
    Off,
}

impl BgaEscapeMode {
    /// Parses the CLI/MCP spelling (`auto`, `on`, `off`).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Lowercase name used in JSON output and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

/// One detected BGA-like pad array on a single component layer.
#[derive(Debug, Clone)]
pub struct BgaArray {
    /// Component reference that owns the pads.
    pub component: String,
    /// Board layer all pads of the array sit on.
    pub layer: usize,
    /// Pad indices in `Board::pads` that belong to this array.
    pub pads: Vec<usize>,
    /// Detected x pitch in board units.
    pub pitch_x: i64,
    /// Detected y pitch in board units.
    pub pitch_y: i64,
    /// Grid centre (midpoint of the row and column extents).
    pub center: Point,
    /// Ring index per entry of `pads`; 0 is the outermost ring.
    pub ring: Vec<usize>,
}

/// Statistics reported by the BGA escape stage.
#[derive(Debug, Clone, Default)]
pub struct BgaEscapeStats {
    /// Effective policy name.
    pub mode: String,
    /// Detected (or forced) arrays.
    pub arrays: usize,
    /// Component references of the arrays in processing order.
    pub components: Vec<String>,
    /// Escape candidate pads considered.
    pub candidates: usize,
    /// Escape vias placed.
    pub vias: usize,
    /// Candidates that produced no legal via.
    pub skipped: usize,
}

impl BgaEscapeStats {
    /// Canonical JSON object for routing output and diagnostics.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "mode": self.mode,
            "arrays": self.arrays,
            "components": self.components,
            "candidates": self.candidates,
            "vias": self.vias,
            "skipped": self.skipped,
        })
    }
}

/// Detects BGA-like pad arrays on a board.
///
/// In [`BgaEscapeMode::Auto`] only components whose single-layer SMD pads form
/// a regular lattice with interior pads are returned. In [`BgaEscapeMode::On`]
/// every component-layer group with at least `min_pads` SMD pads is returned
/// (marked `regular: false` when it fails the lattice checks), which lets the
/// escape planner run on arbitrary dense pad fields. [`BgaEscapeMode::Off`]
/// always returns an empty list.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "geometry-only detection keeps clustering, lattice checks and forced-mode fallback together"
)]
pub fn detect_bga_arrays(board: &Board, mode: BgaEscapeMode, min_pads: usize) -> Vec<BgaArray> {
    if mode == BgaEscapeMode::Off {
        return Vec::new();
    }
    let minimum = min_pads.max(2);
    let force = mode == BgaEscapeMode::On;
    let units_per_um = board.resolution.units_per_micrometer().max(1.0);
    let mut groups: BTreeMap<(String, usize), Vec<usize>> = BTreeMap::new();
    for (index, pad) in board.pads.iter().enumerate() {
        if !pad.is_smd {
            continue;
        }
        groups
            .entry((pad.pin.component.clone(), pad.layer))
            .or_default()
            .push(index);
    }
    let mut arrays = Vec::new();
    for ((component, layer), pads) in groups {
        if pads.len() < minimum {
            continue;
        }
        let points: Vec<Point> = pads
            .iter()
            .filter_map(|&index| board.pads.get(index).map(|pad| pad.shape.report_center()))
            .collect();
        if points.len() != pads.len() {
            continue;
        }
        let duplicate_tolerance = i64_from_f64(units_per_um).max(1);
        let Some(cols) = cluster_axis(
            &points.iter().map(|point| point.x).collect::<Vec<_>>(),
            duplicate_tolerance,
        ) else {
            continue;
        };
        let Some(rows) = cluster_axis(
            &points.iter().map(|point| point.y).collect::<Vec<_>>(),
            duplicate_tolerance,
        ) else {
            continue;
        };
        let grid = if cols.len() >= BGA_MIN_COLS && rows.len() >= BGA_MIN_ROWS {
            lattice_grid(&points, &cols, &rows, duplicate_tolerance)
        } else {
            None
        };
        let Some((cols, rows, pitch_x, pitch_y, col_of, row_of, _regular)) = grid else {
            if !force {
                continue;
            }
            // Forced mode on an irregular dense group: keep the row/column
            // clusters when there are enough of them, otherwise use the pad
            // cloud centroid as a one-row/one-column pseudo grid. Ring order
            // still falls back to radial distance in the escape planner.
            let (forced_cols, forced_rows) = if cols.len() >= 2 && rows.len() >= 2 {
                (cols, rows)
            } else {
                let cx = points.iter().map(|point| point.x).sum::<i64>() / len_i64(points.len());
                let cy = points.iter().map(|point| point.y).sum::<i64>() / len_i64(points.len());
                (vec![cx], vec![cy])
            };
            let pitch_x = pitch_from(&forced_cols);
            let pitch_y = pitch_from(&forced_rows);
            arrays.push(BgaArray {
                component,
                layer,
                pads,
                pitch_x,
                pitch_y,
                center: Point::new(
                    i64::midpoint(
                        forced_cols.first().copied().unwrap_or(0),
                        forced_cols.last().copied().unwrap_or(0),
                    ),
                    i64::midpoint(
                        forced_rows.first().copied().unwrap_or(0),
                        forced_rows.last().copied().unwrap_or(0),
                    ),
                ),
                ring: vec![0; points.len()],
            });
            continue;
        };
        let mut ring = Vec::with_capacity(pads.len());
        for (row, col) in row_of.iter().zip(col_of.iter()) {
            let vertical = (*row).min(rows.len().saturating_sub(1) - *row);
            let horizontal = (*col).min(cols.len().saturating_sub(1) - *col);
            ring.push(vertical.min(horizontal));
        }
        let center = Point::new(
            i64::midpoint(
                cols.first().copied().unwrap_or(0),
                cols.last().copied().unwrap_or(0),
            ),
            i64::midpoint(
                rows.first().copied().unwrap_or(0),
                rows.last().copied().unwrap_or(0),
            ),
        );
        arrays.push(BgaArray {
            component,
            layer,
            pads,
            pitch_x,
            pitch_y,
            center,
            ring,
        });
    }
    arrays
}

fn len_i64(length: usize) -> i64 {
    i64::try_from(length).unwrap_or(1).max(1)
}

fn i64_from_f64(value: f64) -> i64 {
    if value.is_finite() {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "detection tolerance is a finite board-unit distance"
        )]
        let result = value.round() as i64;
        result
    } else {
        0
    }
}

/// Collapses coordinates that differ by at most `tolerance` into one cluster
/// centre. Returns `None` when the input is empty.
fn cluster_axis(values: &[i64], tolerance: i64) -> Option<Vec<i64>> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mut clusters: Vec<(i64, i64, i64)> = Vec::new(); // (sum, count, min)
    for value in sorted {
        if let Some(last) = clusters.last_mut()
            && value - last.2 <= tolerance.max(1)
        {
            last.0 = last.0.saturating_add(value);
            last.1 = last.1.saturating_add(1);
            continue;
        }
        clusters.push((value, 1, value));
    }
    Some(
        clusters
            .into_iter()
            .map(|(sum, count, _)| sum / count.max(1))
            .collect(),
    )
}

/// Validates a regular lattice and maps each pad to its row/column index.
#[expect(
    clippy::type_complexity,
    reason = "the lattice helper returns the normalised grid plus mapping vectors"
)]
fn lattice_grid(
    points: &[Point],
    cols: &[i64],
    rows: &[i64],
    duplicate_tolerance: i64,
) -> Option<(Vec<i64>, Vec<i64>, i64, i64, Vec<usize>, Vec<usize>, bool)> {
    if cols.len() < BGA_MIN_COLS || rows.len() < BGA_MIN_ROWS {
        return None;
    }
    let pitch_x = uniform_pitch(cols)?;
    let pitch_y = uniform_pitch(rows)?;
    if pitch_x <= 0 || pitch_y <= 0 {
        return None;
    }
    let ratio = f64_from_i64(pitch_x) / f64_from_i64(pitch_y);
    if !(1.0 / MAX_PITCH_RATIO..=MAX_PITCH_RATIO).contains(&ratio) {
        return None;
    }
    let tolerance_x = (pitch_x / 4).max(duplicate_tolerance);
    let tolerance_y = (pitch_y / 4).max(duplicate_tolerance);
    let mut col_of = Vec::with_capacity(points.len());
    let mut row_of = Vec::with_capacity(points.len());
    for point in points {
        let col = nearest_index(cols, point.x, tolerance_x)?;
        let row = nearest_index(rows, point.y, tolerance_y)?;
        col_of.push(col);
        row_of.push(row);
    }
    // Require interior pads: QFN/SOIC perimeter rows and connector rows have
    // only outer-ring pads and must not be treated as BGA arrays.
    let interior = row_of
        .iter()
        .zip(col_of.iter())
        .filter(|(row, col)| {
            **row > 0 && **row + 1 < rows.len() && **col > 0 && **col + 1 < cols.len()
        })
        .count();
    if interior == 0 {
        return None;
    }
    let sites = cols.len().checked_mul(rows.len())?;
    let occupancy = f64_from_i64(len_i64(points.len())) / f64_from_i64(len_i64(sites));
    if occupancy < MIN_GRID_OCCUPANCY {
        return None;
    }
    Some((
        cols.to_vec(),
        rows.to_vec(),
        pitch_x,
        pitch_y,
        col_of,
        row_of,
        true,
    ))
}

/// Returns the base pitch of sorted cluster centres when every gap is close to
/// an integer multiple of it (allowing fully depopulated rows or columns).
fn uniform_pitch(centers: &[i64]) -> Option<i64> {
    if centers.len() < 2 {
        return None;
    }
    let gaps: Vec<i64> = centers.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let pitch = gaps.iter().copied().filter(|gap| *gap > 0).min()?;
    for gap in gaps {
        let multiple = f64_from_i64(gap) / f64_from_i64(pitch);
        let nearest = multiple.round();
        if nearest < 1.0 || (multiple - nearest).abs() > MAX_PITCH_DEVIATION {
            return None;
        }
    }
    Some(pitch)
}

fn nearest_index(centers: &[i64], value: i64, tolerance: i64) -> Option<usize> {
    centers
        .iter()
        .enumerate()
        .min_by_key(|(_, center)| (value - **center).abs())
        .filter(|(_, center)| (value - **center).abs() <= tolerance)
        .map(|(index, _)| index)
}

fn pitch_from(centers: &[i64]) -> i64 {
    centers
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .filter(|gap| *gap > 0)
        .min()
        .unwrap_or(0)
}

fn f64_from_i64(value: i64) -> f64 {
    // Board coordinates are bounded well inside the exactly representable
    // integer range of f64, so the conversion is lossless for practical boards.
    #[expect(
        clippy::cast_precision_loss,
        reason = "board coordinates fit exactly in f64 for practical boards"
    )]
    let result = value as f64;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Shape;
    use crate::model::{
        ClearanceMatrix, Layer, Net, NetClass, Pad, PinKey, Resolution, Unit, ViaDef,
    };

    fn bga_board(points: &[(i64, i64)], layer: usize) -> Board {
        let mut pads = Vec::new();
        let mut pins_by_net: Vec<Vec<PinKey>> = vec![Vec::new(); points.len()];
        for (index, &(x, y)) in points.iter().enumerate() {
            let pin = PinKey {
                component: "U1".to_string(),
                pin: format!("P{index}"),
            };
            pads.push(Pad {
                net: Some(index),
                pin: pin.clone(),
                layer,
                is_smd: true,
                shape: Shape::Circle {
                    center: Point::new(x, y),
                    radius: 2_000,
                },
            });
            pins_by_net[index].push(pin);
        }
        let nets = pins_by_net
            .into_iter()
            .enumerate()
            .map(|(net, pins)| Net {
                name: format!("N{net}"),
                class: 0,
                pins,
                fromto: Vec::new(),
            })
            .collect();
        Board {
            name: "bga-detect".to_string(),
            resolution: Resolution {
                unit: Unit::Um,
                value: 10,
            },
            layers: vec![
                Layer {
                    name: "F.Cu".to_string(),
                    signal: true,
                },
                Layer {
                    name: "B.Cu".to_string(),
                    signal: true,
                },
            ],
            outlines: vec![vec![
                Point::new(0, 0),
                Point::new(200_000, 0),
                Point::new(200_000, 200_000),
                Point::new(0, 200_000),
            ]],
            pads,
            nets,
            classes: vec![NetClass {
                name: "default".to_string(),
                width: 2_000,
                clearance: 2_000,
                nets: (0..points.len()).collect(),
                explicit_clearance: false,
                use_via: None,
                via_drill: None,
            }],
            clearance_matrix: ClearanceMatrix::default(),
            vias: vec![ViaDef {
                name: "Via[0-1]_600:300_um".to_string(),
                shapes: vec![
                    (
                        0,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 3_000,
                        },
                    ),
                    (
                        1,
                        Shape::Circle {
                            center: Point::new(0, 0),
                            radius: 3_000,
                        },
                    ),
                ],
                radius: 3_000,
                drill: None,
            }],
            keepouts: Vec::new(),
            planes: Vec::new(),
            traces: Vec::new(),
            placed_vias: Vec::new(),
            components: Vec::new(),
            default_width: 2_000,
            default_clearance: 2_000,
            pad_local_clearances: std::collections::HashMap::new(),
        }
    }

    fn grid_points(rows: i64, cols: i64, pitch: i64) -> Vec<(i64, i64)> {
        let mut points = Vec::new();
        for row in 0..rows {
            for col in 0..cols {
                points.push((100_000 + col * pitch, 100_000 + row * pitch));
            }
        }
        points
    }

    #[test]
    fn detects_regular_bga_lattice_and_ring_order() {
        let board = bga_board(&grid_points(5, 5, 10_000), 0);
        let arrays = detect_bga_arrays(&board, BgaEscapeMode::Auto, DEFAULT_BGA_MIN_PADS);
        assert_eq!(arrays.len(), 1);
        let array = &arrays[0];
        assert_eq!(array.pitch_x, 10_000);
        assert_eq!(array.pitch_y, 10_000);
        // Corner A1-equivalent has ring 0; the centre has ring 2.
        let rings: Vec<usize> = array.ring.clone();
        assert_eq!(rings[0], 0);
        assert_eq!(rings[12], 2);
        assert_eq!(array.center, Point::new(120_000, 120_000));
    }

    #[test]
    fn rejects_two_row_soic_and_perimeter_qfn_groups() {
        let soic: Vec<(i64, i64)> = (0..8)
            .map(|index| {
                (
                    100_000 + (index % 4) * 10_000,
                    100_000 + (index / 4) * 20_000,
                )
            })
            .collect();
        let soic_board = bga_board(&soic, 0);
        assert!(detect_bga_arrays(&soic_board, BgaEscapeMode::Auto, 8).is_empty());
        // Perimeter-only QFN: 4 sides with no interior pads.
        let mut qfn = Vec::new();
        for index in 0..6 {
            qfn.push((100_000 + index * 5_000, 100_000));
            qfn.push((100_000 + index * 5_000, 150_000));
            qfn.push((100_000, 100_000 + index * 5_000));
            qfn.push((150_000, 100_000 + index * 5_000));
        }
        qfn.sort_unstable();
        qfn.dedup();
        let qfn_board = bga_board(&qfn, 0);
        assert!(detect_bga_arrays(&qfn_board, BgaEscapeMode::Auto, 16).is_empty());
    }

    #[test]
    fn forced_mode_accepts_irregular_dense_groups_and_off_never_detects() {
        let mut points = grid_points(4, 4, 10_000);
        points[0] = (100_000, 100_000);
        points[1] = (113_000, 102_000);
        let board = bga_board(&points, 0);
        assert!(detect_bga_arrays(&board, BgaEscapeMode::Auto, 16).is_empty());
        let forced = detect_bga_arrays(&board, BgaEscapeMode::On, 16);
        assert_eq!(forced.len(), 1);
        assert_eq!(forced[0].pads.len(), 16);
        assert!(detect_bga_arrays(&board, BgaEscapeMode::Off, 16).is_empty());
    }

    #[test]
    fn depopulated_rows_keep_uniform_pitch() {
        // 4x4 grid with row 1 removed: gaps of one and two pitches are legal.
        let mut points = grid_points(4, 4, 10_000);
        points.retain(|(_, y)| *y != 110_000);
        let board = bga_board(&points, 0);
        let arrays = detect_bga_arrays(&board, BgaEscapeMode::Auto, 8);
        assert_eq!(arrays.len(), 1);
        assert_eq!(arrays[0].pitch_y, 10_000);
        // Row 1 was removed, so the second row and column now sit one pitch
        // apart at index 0 with the missing row between them.
        assert_eq!(arrays[0].pads.len(), 12);
    }
}
