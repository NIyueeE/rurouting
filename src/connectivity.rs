//! Copper connectivity analysis for existing wiring and planes.

use std::collections::{HashMap, HashSet};

use crate::geom::Shape;
use crate::model::{Board, PinKey};

/// Result of analyzing one net's existing copper connectivity.
#[derive(Debug, Clone, Default)]
pub struct NetAnalysis {
    pin_roots: HashMap<PinKey, usize>,
    plane_roots: HashSet<usize>,
    has_planes: bool,
}

impl NetAnalysis {
    /// Returns the union-find root of a pin, when the pin has copper.
    #[must_use]
    pub fn root(&self, pin: &PinKey) -> Option<usize> {
        self.pin_roots.get(pin).copied()
    }

    /// Returns true when the root is connected to a plane of the net.
    #[must_use]
    pub fn is_plane_root(&self, root: usize) -> bool {
        self.plane_roots.contains(&root)
    }

    /// Returns true when the net declares at least one plane.
    #[must_use]
    pub const fn has_planes(&self) -> bool {
        self.has_planes
    }
}

struct CopperNode {
    layers: Vec<usize>,
    shape: Shape,
}

/// Builds the existing-copper connectivity of one net.
#[must_use]
pub fn analyze_net(board: &Board, net_index: usize) -> NetAnalysis {
    let mut nodes: Vec<CopperNode> = Vec::new();
    let mut pad_nodes: HashMap<PinKey, Vec<usize>> = HashMap::new();
    let mut plane_nodes: Vec<usize> = Vec::new();
    for pad in board.pads.iter().filter(|pad| pad.net == Some(net_index)) {
        let index = nodes.len();
        nodes.push(CopperNode {
            layers: vec![pad.layer],
            shape: pad.shape.clone(),
        });
        pad_nodes.entry(pad.pin.clone()).or_default().push(index);
    }
    for trace in board.traces.iter().filter(|trace| trace.net == net_index) {
        nodes.push(CopperNode {
            layers: vec![trace.layer],
            shape: Shape::Path {
                points: trace.points.clone(),
                radius: trace.width / 2,
            },
        });
    }
    for via in board.placed_vias.iter().filter(|via| via.net == net_index) {
        let Some(definition) = board.vias.get(via.def) else {
            continue;
        };
        nodes.push(CopperNode {
            layers: definition.shapes.iter().map(|(layer, _)| *layer).collect(),
            shape: Shape::Circle {
                center: via.center,
                radius: definition.radius,
            },
        });
    }
    for plane in board.planes.iter().filter(|plane| plane.net == net_index) {
        plane_nodes.push(nodes.len());
        nodes.push(CopperNode {
            layers: vec![plane.layer],
            shape: plane.shape.clone(),
        });
    }
    let mut disjoint = DisjointSet::new(nodes.len());
    for indices in pad_nodes.values() {
        if let Some((&first, rest)) = indices.split_first() {
            for &other in rest {
                disjoint.union(first, other);
            }
        }
    }
    let mut by_layer: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        for &layer in &node.layers {
            by_layer.entry(layer).or_default().push(index);
        }
    }
    for group in by_layer.values() {
        for (position, &first) in group.iter().enumerate() {
            for &second in group.iter().skip(position + 1) {
                if disjoint.find(first) == disjoint.find(second) {
                    continue;
                }
                if nodes[first].shape.violates(&nodes[second].shape, 0) {
                    disjoint.union(first, second);
                }
            }
        }
    }
    let plane_roots: HashSet<usize> = plane_nodes
        .iter()
        .map(|&index| disjoint.find(index))
        .collect();
    let mut pin_roots = HashMap::new();
    for (pin, indices) in pad_nodes {
        if let Some(&first) = indices.first() {
            pin_roots.insert(pin, disjoint.find(first));
        }
    }
    NetAnalysis {
        pin_roots,
        plane_roots,
        has_planes: !plane_nodes.is_empty(),
    }
}

struct DisjointSet {
    parents: Vec<usize>,
    ranks: Vec<u8>,
}

impl DisjointSet {
    fn new(size: usize) -> Self {
        Self {
            parents: (0..size).collect(),
            ranks: vec![0; size],
        }
    }

    fn find(&mut self, node: usize) -> usize {
        let mut current = node;
        while self.parents[current] != current {
            let parent = self.parents[current];
            let grandparent = self.parents[parent];
            self.parents[current] = grandparent;
            current = parent;
        }
        current
    }

    fn union(&mut self, first: usize, second: usize) {
        let first_root = self.find(first);
        let second_root = self.find(second);
        if first_root == second_root {
            return;
        }
        let first_rank = self.ranks[first_root];
        let second_rank = self.ranks[second_root];
        match first_rank.cmp(&second_rank) {
            std::cmp::Ordering::Less => self.parents[first_root] = second_root,
            std::cmp::Ordering::Greater => self.parents[second_root] = first_root,
            std::cmp::Ordering::Equal => {
                self.parents[second_root] = first_root;
                if let Some(rank) = self.ranks.get_mut(first_root) {
                    *rank = rank.saturating_add(1);
                }
            }
        }
    }
}
