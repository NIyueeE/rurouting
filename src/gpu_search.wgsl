// Opt-in GPU hybrid search: exact obstacle-aware reverse cost-to-go field.
//
// Label-correcting (SPFA) relaxation over the router's exact search graph,
// batched several rounds per submit. Integer arithmetic only: the field is the
// exact optimal cost-to-go for the current map snapshot, history, layer
// penalties, foreign/soft mode, via rules and 45/90-degree diagonal policy.
// Lane/via guides stay on the CPU fallback because their distance penalties are
// floating point.
//
// Buffer layout:
//   aux[0..24]   params (layout below)
//   aux[24..]    layer penalties, via table, target states, source bitset
//   state_arrays blocked[states], then via_blocked[states]
//   history      history cost per cell (read only when history_present != 0)
//   counters     per-round frontier counts, best source, overflow, next mins
//
// Parameter words: 0 width, 1 height, 2 cells, 3 layers, 4 own, 5 soft,
// 6 allows_diagonal, 7 forbid_vias, 8 via_cost, 9 foreign_penalty,
// 10 history_present, 11 via_entry_count, 12 via_table_off, 13 targets_off,
// 14 n_targets, 15 is_source_off, 16 frontier_capacity, 17 rounds_per_batch,
// 18 states, 19 signal_mask; layer penalties start at word 24.

// Unreachable sentinel and the largest representable path cost. Keeping them
// distinct means a reachable path with a near-saturated cost is still found
// (and reported as a cost overflow to the CPU fallback) instead of being
// misclassified as unreachable.
const INF: u32 = 0xffffffffu;
const COST_CAP: u32 = 0xfffffffeu;
const HARD_BLOCK: u32 = 0xffffffffu;
const EDGE_BLOCK: u32 = 0xfffffffeu;
const PARAM_WORDS: u32 = 24u;

@group(0) @binding(0) var<storage, read> aux: array<u32>;
@group(0) @binding(1) var<storage, read> state_arrays: array<u32>;
@group(0) @binding(2) var<storage, read> history: array<u32>;
@group(0) @binding(3) var<storage, read_write> dist: array<atomic<u32>>;
@group(0) @binding(4) var<storage, read_write> frontier_a: array<u32>;
@group(0) @binding(5) var<storage, read_write> frontier_b: array<u32>;
@group(0) @binding(6) var<storage, read_write> counters: array<atomic<u32>>;
@group(0) @binding(7) var<storage, read> round_ids: array<u32>;

fn param(index: u32) -> u32 {
    return aux[index];
}

fn passable(value: u32, own: u32, soft: u32) -> bool {
    return value == 0u || value == own || (soft != 0u && value != HARD_BLOCK && value != EDGE_BLOCK);
}

// Saturating cost addition capped at COST_CAP (below the unreachable sentinel),
// mirroring the CPU search's saturating arithmetic without wrap-around.
fn sat_add(a: u32, b: u32) -> u32 {
    if a >= COST_CAP || b >= COST_CAP || a > COST_CAP - b {
        return COST_CAP;
    }
    return a + b;
}

fn is_source_state(state: u32) -> bool {
    let word = aux[param(15u) + (state >> 5u)];
    return ((word >> (state & 31u)) & 1u) != 0u;
}

// Relaxes one reverse edge into `t` with candidate distance `nd` during round
// `r`, appending `t` to the next frontier when it improves and tracking the
// best source distance and the minimum next-frontier distance for early stop.
fn relax_state(t: u32, nd: u32, r: u32) {
    let cap = param(16u);
    let batch = param(17u);
    var old = atomicLoad(&dist[t]);
    loop {
        if (nd >= old) {
            break;
        }
        let res = atomicCompareExchangeWeak(&dist[t], old, nd);
        if (res.exchanged) {
            let idx = atomicAdd(&counters[r + 1u], 1u);
            if (idx < cap) {
                if ((r & 1u) == 0u) {
                    frontier_b[idx] = t;
                } else {
                    frontier_a[idx] = t;
                }
            } else {
                atomicStore(&counters[batch + 2u], 1u);
            }
            atomicMin(&counters[batch + 4u + r], nd);
            if (is_source_state(t)) {
                atomicMin(&counters[batch + 1u], nd);
            }
            break;
        }
        old = res.old_value;
    }
}

@compute @workgroup_size(256)
fn init_dist(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let states = param(18u);
    let stride = nwg.x * 256u;
    var i = gid.x;
    loop {
        if (i >= states) {
            break;
        }
        atomicStore(&dist[i], INF);
        i = i + stride;
    }
}

@compute @workgroup_size(64)
fn seed_targets(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let n = param(14u);
    let off = param(13u);
    let stride = nwg.x * 64u;
    var i = gid.x;
    loop {
        if (i >= n) {
            break;
        }
        let t = aux[off + i];
        atomicStore(&dist[t], 0u);
        frontier_a[i] = t;
        i = i + stride;
    }
}

@compute @workgroup_size(128)
fn expand_round(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let r = round_ids[0];
    let in_slot = r & 1u;
    let cur_count = atomicLoad(&counters[r]);
    let stride = nwg.x * 128u;
    let width = param(0u);
    let height = param(1u);
    let cells = param(2u);
    let layers = param(3u);
    let own = param(4u);
    let soft = param(5u);
    let allow_diag = param(6u);
    let forbid_vias = param(7u);
    let via_cost = param(8u);
    let foreign_penalty = param(9u);
    let hist_present = param(10u);
    let via_entry_count = param(11u);
    let via_table_off = param(12u);
    let signal_mask = param(19u);
    let layer_off = PARAM_WORDS;
    let dirs = array<vec3<i32>, 8>(
        vec3<i32>(1, 0, 10), vec3<i32>(-1, 0, 10),
        vec3<i32>(0, 1, 10), vec3<i32>(0, -1, 10),
        vec3<i32>(1, 1, 14), vec3<i32>(1, -1, 14),
        vec3<i32>(-1, 1, 14), vec3<i32>(-1, -1, 14),
    );
    var i = gid.x;
    loop {
        if (i >= cur_count) {
            break;
        }
        let s = select(frontier_b[i], frontier_a[i], in_slot == 0u);
        let ds = atomicLoad(&dist[s]);
        let layer = s / cells;
        let cell = s % cells;
        let layer_base = layer * cells;
        let value = state_arrays[s];
        let foreign = value != 0u && value != own;
        let allowed = passable(value, own, soft);
        let routable = (signal_mask & (1u << layer)) != 0u;
        if (routable && allowed) {
            let history_cost = select(0u, history[cell], hist_present != 0u);
            let layer_cost = aux[layer_off + layer];
            let enter_extra = layer_cost + history_cost + select(0u, foreign_penalty, foreign);
            let cx = cell % width;
            let cy = cell / width;
            for (var di = 0u; di < 8u; di = di + 1u) {
                let dir = dirs[di];
                let step_x = dir.x;
                let step_y = dir.y;
                let step_cost = u32(dir.z);
                if (step_x != 0 && step_y != 0 && allow_diag == 0u) {
                    continue;
                }
                let px = i32(cx) - step_x;
                let py = i32(cy) - step_y;
                if (px < 0 || py < 0 || px >= i32(width) || py >= i32(height)) {
                    continue;
                }
                let pcell = u32(py) * width + u32(px);
                let pstate = layer_base + pcell;
                // CPU A* seeds sources unconditionally and can leave a blocked
                // source (soft searches start from unfiltered pin cells), so a
                // non-passable predecessor is allowed when it is a source.
                if (!passable(state_arrays[pstate], own, soft) && !is_source_state(pstate)) {
                    continue;
                }
                if (step_x != 0 && step_y != 0) {
                    let side_a = layer_base + cy * width + u32(px);
                    let side_b = layer_base + u32(py) * width + cx;
                    if (!passable(state_arrays[side_a], own, soft) || !passable(state_arrays[side_b], own, soft)) {
                        continue;
                    }
                }
                let nd = sat_add(sat_add(ds, step_cost), enter_extra);
                relax_state(pstate, nd, r);
            }
        }
        if (forbid_vias == 0u && via_entry_count > 0u) {
            // A forward via needs hard trace passability on the destination
            // layer and via passability on every layer of the definition.
            let hard_trace = value == 0u || value == own;
            if (hard_trace) {
                let history_cost = select(0u, history[cell], hist_present != 0u);
                let via_nd = sat_add(sat_add(ds, via_cost), history_cost);
                for (var e = 0u; e < via_entry_count; e = e + 1u) {
                    let base = via_table_off + e * 3u;
                    let from_layer = aux[base];
                    let to_layer = aux[base + 1u];
                    let def_mask = aux[base + 2u];
                    if (to_layer != layer) {
                        continue;
                    }
                    var ok = true;
                    for (var l = 0u; l < layers; l = l + 1u) {
                        if (((def_mask >> l) & 1u) != 0u) {
                            let v = state_arrays[cells * layers + l * cells + cell];
                            if (v != 0u && v != own) {
                                ok = false;
                            }
                        }
                    }
                    if (!ok) {
                        continue;
                    }
                    relax_state(from_layer * cells + cell, via_nd, r);
                }
            }
        }
        i = i + stride;
    }
}
