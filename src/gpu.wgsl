// Exact 64-bit integer obstacle-map rasterizer.
//
// Jobs are built by the CPU from board shapes and split into 8x8 cell tiles.
// One workgroup handles one tile. The CPU-side phase ordering is reproduced
// with atomic reductions into a state buffer and a min/max scratch buffer so
// the final cell values are bit-identical to the integer CPU rasterizer.

const HARD_BLOCK: u32 = 0xffffffffu;
// Written by the Stamp phase for board-edge clearance; no later phase may
// unblock it, so a pad halo reaching the edge band promotes the cell instead.
const EDGE_BLOCK: u32 = 0xfffffffeu;
const JOB_WORDS: u32 = 8u;
const TILE_WORDS: u32 = 5u;

@group(0) @binding(0) var<storage, read> params: array<i64>;
@group(0) @binding(1) var<storage, read> inside: array<u32>;
@group(0) @binding(2) var<storage, read> jobs: array<i64>;
@group(0) @binding(3) var<storage, read> vertices: array<i64>;
@group(0) @binding(4) var<storage, read> tiles: array<u32>;
@group(0) @binding(5) var<storage, read_write> state: array<atomic<u32>>;
@group(0) @binding(6) var<storage, read_write> scratch: array<atomic<u32>>;

// Returns vec2(lo, hi) for a 64-bit by 64-bit product. The operands are bounded
// by the host-side coordinate checks to at most 61-bit values, so hi never
// overflows.
fn mul_wide(a: u64, b: u64) -> vec2<u64> {
    let a_lo = a & 0xfffffffflu;
    let a_hi = a >> 32u;
    let b_lo = b & 0xfffffffflu;
    let b_hi = b >> 32u;
    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;
    let mid = (p0 >> 32u) + (p1 & 0xfffffffflu) + (p2 & 0xfffffffflu);
    let lo = (p0 & 0xfffffffflu) | (mid << 32u);
    let hi = p3 + (p1 >> 32u) + (p2 >> 32u) + (mid >> 32u);
    return vec2<u64>(lo, hi);
}

fn wide_le(left: vec2<u64>, right: vec2<u64>) -> bool {
    return left.y < right.y || (left.y == right.y && left.x <= right.x);
}

fn point_segment_within(
    px: i64,
    py: i64,
    ax: i64,
    ay: i64,
    bx: i64,
    by: i64,
    threshold: i64,
) -> bool {
    if (threshold < 0li) {
        return false;
    }
    let threshold_sq = threshold * threshold;
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let length_sq = vx * vx + vy * vy;
    if (length_sq == 0li) {
        return wx * wx + wy * wy <= threshold_sq;
    }
    let projection = wx * vx + wy * vy;
    if (projection <= 0li) {
        return wx * wx + wy * wy <= threshold_sq;
    }
    if (projection >= length_sq) {
        let dx = px - bx;
        let dy = py - by;
        return dx * dx + dy * dy <= threshold_sq;
    }
    let cross = vx * wy - vy * wx;
    let abs_cross = select(cross, -cross, cross < 0li);
    let lhs = mul_wide(u64(abs_cross), u64(abs_cross));
    let rhs = mul_wide(u64(threshold_sq), u64(length_sq));
    return wide_le(lhs, rhs);
}

fn point_in_polygon(px: i64, py: i64, base: u32, count: u32) -> bool {
    if (count < 3u) {
        return false;
    }
    let last = base + (count - 1u) * 2u;
    var prev_x = vertices[last];
    var prev_y = vertices[last + 1u];
    var inside = false;
    for (var i = 0u; i < count; i = i + 1u) {
        let index = base + i * 2u;
        let cur_x = vertices[index];
        let cur_y = vertices[index + 1u];
        if ((cur_y > py) != (prev_y > py)) {
            let dy = cur_y - prev_y;
            let dx = cur_x - prev_x;
            let wx = px - prev_x;
            let wy = py - prev_y;
            let side = wx * dy - wy * dx;
            if ((dy > 0li && side > 0li) || (dy < 0li && side < 0li)) {
                inside = !inside;
            }
        }
        prev_x = cur_x;
        prev_y = cur_y;
    }
    return inside;
}

fn shape_contains(
    kind: i64,
    base: u32,
    count: u32,
    radius: i64,
    inflate: i64,
    px: i64,
    py: i64,
) -> bool {
    if (kind == 0li) {
        let reach = radius + inflate;
        if (reach < 0li) {
            return false;
        }
        let cx = vertices[base];
        let cy = vertices[base + 1u];
        let dx = px - cx;
        let dy = py - cy;
        return dx * dx + dy * dy <= reach * reach;
    }
    if (kind == 2li) {
        let ax = vertices[base];
        let ay = vertices[base + 1u];
        let bx = vertices[base + 2u];
        let by = vertices[base + 3u];
        return point_segment_within(px, py, ax, ay, bx, by, radius);
    }
    if (point_in_polygon(px, py, base, count)) {
        return true;
    }
    if (inflate <= 0li) {
        return false;
    }
    for (var i = 0u; i < count; i = i + 1u) {
        let next = select(i + 1u, 0u, i + 1u >= count);
        let a_index = base + i * 2u;
        let b_index = base + next * 2u;
        if (point_segment_within(
            px,
            py,
            vertices[a_index],
            vertices[a_index + 1u],
            vertices[b_index],
            vertices[b_index + 1u],
            inflate,
        )) {
            return true;
        }
    }
    return false;
}

@compute @workgroup_size(64)
fn init_state(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let elements = u32(params[6]);
    let index = (wid.y * nwg.x + wid.x) * 64u + lid;
    if (index >= elements) {
        return;
    }
    let cells = u32(params[5]);
    let cell = index % cells;
    let value = select(HARD_BLOCK, 0u, inside[cell] != 0u);
    atomicStore(&state[index], value);
    atomicStore(&scratch[index], 0xffffffffu);
    atomicStore(&scratch[elements + index], 0u);
}

@compute @workgroup_size(64)
fn mark_jobs(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let tile_index = wid.y * nwg.x + wid.x;
    let tile_word = tile_index * TILE_WORDS;
    let job_index = tiles[tile_word];
    if (job_index == 0xffffffffu) {
        return;
    }
    let x0 = tiles[tile_word + 1u];
    let y0 = tiles[tile_word + 2u];
    let x1 = tiles[tile_word + 3u];
    let y1 = tiles[tile_word + 4u];
    let x = x0 + lid % 8u;
    let y = y0 + lid / 8u;
    if (x > x1 || y > y1) {
        return;
    }
    let job_word = job_index * JOB_WORDS;
    let kind = jobs[job_word];
    let mode = jobs[job_word + 1u];
    let value = jobs[job_word + 2u];
    let base = u32(jobs[job_word + 3u]);
    let count = u32(jobs[job_word + 4u]);
    let radius = jobs[job_word + 5u];
    let inflate = jobs[job_word + 6u];
    let layer_base = u32(jobs[job_word + 7u]);
    let pitch = params[2];
    let px = params[0] + i64(x) * pitch;
    let py = params[1] + i64(y) * pitch;
    if (!shape_contains(kind, base, count, radius, inflate, px, py)) {
        return;
    }
    let elements = u32(params[6]);
    let index = layer_base + y * u32(params[3]) + x;
    if (index >= elements) {
        return;
    }
    if (mode == 0li) {
        atomicMax(&state[index], u32(value));
    } else {
        let net = u32(value);
        atomicMin(&scratch[index], net);
        atomicMax(&scratch[elements + index], net);
    }
}

@compute @workgroup_size(64)
fn finalize_pad(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let elements = u32(params[6]);
    let index = (wid.y * nwg.x + wid.x) * 64u + lid;
    if (index >= elements) {
        return;
    }
    let low = atomicLoad(&scratch[index]);
    let high = atomicLoad(&scratch[elements + index]);
    if (low != 0xffffffffu) {
        var next = atomicLoad(&state[index]);
        if (low != high) {
            next = HARD_BLOCK;
        } else if (next == 0u || next == high) {
            next = high;
        } else {
            next = HARD_BLOCK;
        }
        atomicStore(&state[index], next);
    }
    atomicStore(&scratch[index], 0xffffffffu);
    atomicStore(&scratch[elements + index], 0u);
}

@compute @workgroup_size(64)
fn finalize_copper(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    let elements = u32(params[6]);
    let index = (wid.y * nwg.x + wid.x) * 64u + lid;
    if (index >= elements) {
        return;
    }
    let low = atomicLoad(&scratch[index]);
    let high = atomicLoad(&scratch[elements + index]);
    if (low == 0xffffffffu) {
        return;
    }
    var next = atomicLoad(&state[index]);
    if (low != high) {
        next = HARD_BLOCK;
    } else if (next == 0u || next == high) {
        next = high;
    } else {
        next = HARD_BLOCK;
    }
    atomicStore(&state[index], next);
}
