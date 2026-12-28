//! Via design-for-manufacturing policy shared by routing, DRC and reporting.

use crate::model::{Board, Via};

/// Suggested KiCad/Freerouting hole-to-hole clearance in micrometres.
pub const DEFAULT_HOLE_TO_HOLE_CLEARANCE_UM: f64 = 250.0;
/// Suggested KiCad/Freerouting hole-to-copper clearance in micrometres.
pub const DEFAULT_HOLE_CLEARANCE_UM: f64 = 250.0;

/// Resolved via DFM constraints and per-padstack drill knowledge.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DfmOptions {
    /// Allow a via center inside a same-net SMD pad.
    pub via_in_pad: bool,
    /// Allow via copper to touch same-net SMD pad copper.
    pub via_touching_pad: bool,
    /// Minimum edge-to-edge drill spacing between every pair of vias.
    pub hole_to_hole_clearance: i64,
    /// Minimum edge-to-edge spacing between a via drill and foreign copper.
    pub hole_clearance: i64,
    /// Resolved drill diameter (not radius) per via definition, in board units.
    pub via_drills: Vec<Option<i64>>,
}

impl DfmOptions {
    /// Resolves the drill diameter for one via definition, falling back to
    /// drill data carried by the board itself.
    #[must_use]
    pub fn drill_for(&self, board: &Board, definition: usize) -> Option<i64> {
        self.via_drills
            .get(definition)
            .copied()
            .flatten()
            .or_else(|| board.vias.get(definition).and_then(|via| via.drill))
    }

    /// Resolves the drill radius for one via definition.
    #[must_use]
    pub fn hole_radius_for(&self, board: &Board, definition: usize) -> Option<i64> {
        self.drill_for(board, definition)
            .map(|drill| drill.saturating_add(1).div_euclid(2).max(1))
    }

    /// Largest known via drill radius on the board.
    #[must_use]
    pub fn max_hole_radius(&self, board: &Board) -> Option<i64> {
        (0..board.vias.len())
            .filter_map(|definition| self.hole_radius_for(board, definition))
            .max()
    }

    /// Returns `(resolved, total)` via definitions with known drill data.
    #[must_use]
    pub fn drill_coverage(&self, board: &Board) -> (usize, usize) {
        let resolved = (0..board.vias.len())
            .filter(|&definition| self.drill_for(board, definition).is_some())
            .count();
        (resolved, board.vias.len())
    }

    /// Names of via definitions whose drills are unknown.
    #[must_use]
    pub fn missing_drills(&self, board: &Board) -> Vec<String> {
        board
            .vias
            .iter()
            .enumerate()
            .filter(|&(index, _)| self.drill_for(board, index).is_none())
            .map(|(_, definition)| definition.name.clone())
            .collect()
    }

    /// Checks the configured drill edge-to-edge spacing between two vias.
    /// Unknown drills cannot be checked and are reported separately.
    #[must_use]
    pub fn vias_conflict_hole_spacing(&self, board: &Board, first: &Via, second: &Via) -> bool {
        let (Some(first_radius), Some(second_radius)) = (
            self.hole_radius_for(board, first.def),
            self.hole_radius_for(board, second.def),
        ) else {
            return false;
        };
        let required = first_radius
            .saturating_add(second_radius)
            .saturating_add(self.hole_to_hole_clearance.max(0));
        first.center.distance_sq(second.center) < i128::from(required) * i128::from(required)
    }
}
