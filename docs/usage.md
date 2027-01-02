# Usage

> English | [简体中文](usage.zh.md)

This page covers installation, input formats, the CLI and the MCP server. For
the DSN-routing agent workflow, the `rurouting-agent/1` contract, BoardProfile
with `layout_score`, layout feedback, review decisions and hosted route jobs
and artifacts see [Agent routing](agent.md). For the internal router design see
[Router architecture](router.md); for measured results see
[Benchmarks and performance](benchmarks.md).

## Install

Prebuilt archives are on the [Releases](https://github.com/NIyueeE/rurouting/releases)
page for Linux x86_64/arm64 (static musl), macOS x86_64/arm64 and Windows
x86_64.

Build from source with a stable Rust toolchain:

```bash
cargo build --release
```

The binary is `target/release/rurouting`. The default build enables the `gpu`
Cargo feature and uses the `auto` GPU obstacle-map policy: early map builds
and maps outside the auto size window stay on the CPU, and a later rebuild
attempts the GPU only when it is eligible. If no supported adapter or driver is
available it falls back to the CPU automatically. Build without GPU
dependencies with:

```bash
cargo build --release --no-default-features
```

The router is a single headless binary. It does not need a JVM, a Python
runtime or a GUI process.

## Quick start

```bash
rurouting -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
```

`-de` reads the design, `-do` writes a Specctra SES and `-drc` writes a JSON
clearance report.

For a read-only short BoardProfile and `layout_score` summary (no routing and
no files written):

```bash
rurouting profile -de tests/fixtures/two_pin.dsn
```

## Input formats

| Input | Role |
|-------|------|
| `.dsn` | primary Specctra design |
| `.json` | primary `KiCad` JSON board (the schema used by Freerouting) |
| `.rules` | supplemental Specctra width, clearance, class and padstack rules |
| `.kicad_dru` | supplemental `KiCad` clearance and creepage rules |
| `.kicad_pro` | minimum track/connection width, copper-to-edge clearance (including an explicit zero) and net-class `via_drill` |
| `.kicad_pcb` | setup trace minima, zone clearance floors, copper `gr_text` keepouts and footprint/pad local clearances |
| `routing-intent.json` | supplemental `easyeda-routing-intent/1` sidecar for pour-deferred nets and fixed physical obstacles |
| diff-pair metadata | explicit `rurouting-diff-pairs/1` JSON supplied with `--diff_pairs`/`--diff_pairs_file`, MCP `diff_pairs`/`diff_pairs_file` or a job-file field; pair membership is never inferred from net names |
| `.ses` | verification-only Specctra session for `--ses` / MCP `drc` `ses`/`ses_text`; not a routing input |

Join supplemental files with `+` after the primary input:

```text
-de board.dsn+board.rules+board.kicad_dru+board.kicad_pro+board.kicad_pcb
```

`routing-intent.json` (or `*.routing-intent.json`) is recognized by name as an
intent sidecar, not as a primary board; join it with `+` or place it next to
the primary design, where a sibling `routing-intent.json` is discovered
automatically.

An `.ses` session is not accepted as a primary design or routing input. It can
only be passed to `--ses` (or MCP `drc` `ses`/`ses_text`) for independent
verification. The `.json` reader expects the Freerouting `KiCad` JSON schema,
not a `.kicad_pcb` file renamed to `.json`.

### Differential-pair metadata

Differential pairs are never inferred from net names. Pair groups come from an
explicit `rurouting-diff-pairs/1` JSON document passed as `--diff_pairs <json|file>`
(inline JSON starting with `{` or a file path), `--diff_pairs_file <file>`, MCP
`diff_pairs` (object or JSON text) / `diff_pairs_file` (path), or the same
fields in a `rurouting-job/1` file. All distances are in micrometres:

```json
{
  "schema": "rurouting-diff-pairs/1",
  "pairs": [
    {"name": "TX", "a": "TXP", "b": "TXN", "gap": 200, "width": 150, "target_skew": 50}
  ]
}
```

`a` is the leader routed first and `b` the follower; `name`, `gap`, `width`
and `target_skew` are optional (`name` defaults to `a/b`, `gap` to the pairwise
class clearance, `width` to the class widths, and `target_skew` to 0 = match as
closely as the geometry allows). Every net may appear in at most one group,
`a` must differ from `b`, and each group may name only existing nets.

The declared values are validated against the board before routing:
`width` may narrow the pair traces below their class widths but must not
exceed either class width or fall below the board default width (the obstacle
maps are built from class widths and stay conservative only for narrower
traces); `gap` must not exceed the pairwise class clearance, because the
ordinary exact clearance map is the hard legality gate and a larger declared
gap would otherwise be silently violated. Raise the net-class clearance when a
wider pair gap is needed.

With metadata present, `--router.diff_pair_routing <auto|on|off>` (default
`auto`) enables the pair trace width, leader-first ordering, the follower's
soft distance-band coupling guide derived from the leader's routed copper and
exact post-route gap/coupling reporting; `--router.diff_pair_meander
<auto|on|off>` (default `auto`) enables the shorter-net length equalization
pass. `on` requires metadata; `off` disables that stage even when metadata is
supplied. Without metadata nothing changes and `routing.diff_pairs` is null.
Coupled dual-net negotiation is not implemented: each pair net is still routed
by the ordinary single-net A*, so the declared gap and width are enforced and
measured, the follower is softly guided alongside the leader, and the shorter
net is equalized by a final meander pass, but the two nets are not routed as
one simultaneous geometric object. Long, asymmetric or multi-pin pairs may
therefore end with a lower coupling ratio; the per-pair report states the
actual lengths, skew before/after, target, exact minimum gap, coupling ratio
and meander status instead of hiding it.

### Specctra DSN

| Scope | Supported |
|-------|-----------|
| `structure` | layers, boundary shapes (duplicate representations are normalized), via names, width/clearance rules, named keepouts including `wire_keepout`, planes; no-op `grid` scopes are skipped without warnings; plane `window` cutout scopes are skipped with a `plane_window_skipped` warning because planes are modeled as solid polygons |
| `placement` | components, placements, rotation, front/back, `lock_type position`, `place_control` flip style |
| `library` | images, pins (including pin-local rotation) and image keepouts; padstacks with circle, rect, polygon and path shapes |
| `network` | nets with pins and `fromto`, net classes with width/clearance rules and `(circuit (use_via ...))` selections |
| `wiring` | existing wires and vias, preserving `(type protect)` in SES output |

Typed rules such as `(clearance 50 (type smd_smd))` and `class_class` scopes
populate the clearance matrix over trace, SMD, pin, via, area and boundary
classes. A typed rule in the `structure` scope is a PCB-level default. A typed
rule declared inside a net class is class-local: for pad pairs it applies to
matching pad types on that same net class (for example same-class SMD-SMD
pads) and takes precedence over the class's untyped clearance. Pads in
different net classes keep the class-to-class clearance (the larger class
clearance when no `class_class` rule exists). The router and DRC query the
matrix by item class. A positive clearance is a minimum: a gap exactly equal
to the required clearance is legal, while touching foreign copper at zero
clearance is a violation. Planes take part in connectivity, and
`--router.plane_as_obstacle` can treat them as obstacles for foreign nets.

If a DSN omits its `(resolution <unit> <value>)` value, the parser reports a
`default_resolution_used` warning and uses the default 100 units per declared
unit instead of silently choosing the scale.

### KiCad and EasyEDA compatibility

KiCad-exported DSNs often put a pin-local `(rotate ...)` scope before the pin
name and quote component references that contain spaces, producing references
such as `"From Stimlator"-1`. Both forms are parsed. Image keepouts for
mounting holes and connector shields are instantiated per placement.

A supplemental `.kicad_pcb` maps canonical `F.Cu`, `B.Cu` and `InN.Cu` layer
names onto DSN aliases. It also turns top-level copper `gr_text` into
conservative rectangular keepouts; multiline text is bounded by its longest
line rather than by the concatenated character count. Footprint and pad
`(clearance ...)` overrides are imported per component pin and used as
conservative clearance floors in obstacle maps and DRC. A `.kicad_pro` value of
`min_copper_edge_clearance: 0` overrides the default 250 um edge rule.

EasyEDA Pro exports can contain two `boundary` entries for the same board
perimeter; identical loops are normalized before inside/outside
classification. `wire_keepout` shapes enter the obstacle model like `keepout`
shapes, existing copper marked `(type protect)` keeps that marker in SES
output, and new vias use the net class's selected `use_via` padstack.

Raw EasyEDA Pro DSN exports can also emit fixed footprint copper (power rings,
QFN escape copper and similar) as width-bearing `keepout` paths without a net,
and sometimes as named net-less `wire` or `via` entries. That copper then
blocks every net, including the net that owns it, and the router cannot infer
the missing net ownership from the DSN alone. Supply an optional fixed-copper
net map instead of rewriting the DSN:

- CLI: `--fixed_copper_nets '{"kodb323fcdf258a34fe127_p1":"1.2V", ...}'` or
  `--fixed_copper_map <file>` (a JSON file with the same object, optionally
  wrapped as `{"fixed_copper_nets": {...}}`).
- MCP `inspect`, `drc` and `route`: `fixed_copper_nets` object or
  `fixed_copper_map` path; `rurouting-job/1` files accept both and resolve a
  relative `fixed_copper_map` from the job file directory.

Keys match structure names: `(keepout <name> ...)`/`(wire_keepout <name> ...)`
entries and, when present, named net-less wiring entries (`(name <key>)` in a
`wire` or `via` scope, or a leading identifier on `wire`). Each matched
width-bearing keepout path is removed from keepout handling and becomes
protected net-owned copper (`(wire ... (net <net>) (type protect))` semantics),
per layer; named net-less wires and vias are assigned the mapped net and marked
protected. Unmapped keepouts stay keepouts. Unknown map keys, target nets that
do not exist, non-width keepouts, conflicting existing wiring and keys that
match more than one item are reported explicitly (`fixed_copper_map_unknown_key`,
`fixed_copper_map_net_unknown`, `fixed_copper_map_unconverted`,
`fixed_copper_map_multiple_matches`); converted counts per net are reported by
`fixed_copper_map_applied` and the structured `fixed_copper` object in
`inspect`, `drc` and `route` results, including `converted_keepout_paths`,
`converted_wires`, `converted_vias`, `converted_by_net` and
`remaining_width_keepout_paths`. When width-bearing keepouts remain unmapped,
`inspect` and `route` still report `fixed_copper_exported_as_keepout` so the
limitation is visible rather than silently changing connectivity.

### Supplemental files

Specctra `.rules` updates widths, typed clearances, classes and via padstacks.
`.kicad_pro` supplies minimum width, copper-to-edge overrides and per-net-class
`via_drill` values for via DFM checks. `.kicad_pcb`
reads setup minima, zone clearance floors, top-level copper text and
footprint/pad local clearances. A supplemental `.kicad_dru` translates
`NetName` and `NetClass` clearance rules; other condition terms are applied
conservatively.

### Routing intent

`routing-intent.json` (schema `easyeda-routing-intent/1`) declares nets that
are deliberately not routed but stay physical copper. A sibling
`routing-intent.json` next to the primary `.dsn`/`.json` is loaded
automatically; `design` can also join it with `+`. MCP tools accept the same
object inline as `routing_intent`; providing both inline and file/sibling
intent is rejected. The format is:

```json
{
  "schema": "easyeda-routing-intent/1",
  "pourNets": [
    {
      "net": "GND",
      "routerAction": "do-not-route",
      "connection": "top-and-bottom-copper-pour-with-stitching-vias",
      "unroutedStatus": "deferred-intentional-pour"
    }
  ],
  "fixedObstacleNets": [
    {
      "net": "__ROUTING_NO_NET_OBSTACLES__",
      "routerAction": "do-not-route",
      "connection": "none",
      "drc": "physical-copper-remains-visible"
    }
  ]
}
```

- `pourNets` are pour-deferred: they create no routing connections, are not
  listed in `routing.unrouted` or failed results and are not automatic
  routing targets. Their pads remain in the obstacle map and take part in real
  DRC.
- `fixedObstacleNets` are fixed physical obstacles with no connection target.
  They create no connections and are not reported as failed, but their
  geometric DRC is reported. The net `__ROUTING_NO_NET_OBSTACLES__` is always
  treated this way by name, with or without the file.
- `routerAction` must be `do-not-route`; `connection`, `unroutedStatus` and
  `drc` are echoed as metadata. A net with no matching design net produces
  `routing_intent_net_unknown`; duplicate roles are rejected.
- `ignore_net_classes` and routing intent are independent. An ignored class
  still removes its nets from routing targets, and fixed-input findings that
  involve it move to `ignored_class_violations`. A net declared in `pourNets`
  or `fixedObstacleNets` (or `__ROUTING_NO_NET_OBSTACLES__`) instead stays in
  real blocking `violations` even when its class is also ignored. New-copper
  findings against ignored copper remain blocking.
- `inspect`, `layout_profile` and `review` report the roles in
  `layout.connectivity` (`pour_deferred_nets`, `fixed_obstacle_nets`,
  `do_not_route_nets`, `routing_intent`); `route` and `drc` echo the intent in
  `requested_options.routing_intent` / `effective_options.routing_intent`.
  `routing_intent_loaded` and `routing_intent_builtin_no_connect` diagnostics
  record the source and the automatic sentinel rule.
- Via DFM is unchanged: `via_drills_um`, `default_via_drill_um` and
  `via_dfm_fixed_copper` still apply, including fixed-input via findings under
  `warn`/`error`/`ignore`.

## CLI

```text
rurouting -de <design.dsn> -do <output.ses> [-drc <report.json>] [options]
rurouting -de <design.dsn> --ses <route.ses> [--ses_report <report.json>] [options]
rurouting profile -de <design.dsn> [options]
```

- `-de <file>[+<extra>...]`: primary Specctra `.dsn` or `KiCad` `.json` board,
  plus optional `.rules`, `.kicad_dru`, `.kicad_pro` and `.kicad_pcb` files.
- `rurouting profile -de <design> [options]`: read-only short summary of the
  BoardProfile and `layout_score` (hard gate, risk dimensions, connections,
  pin escape, airwire and completion score) printed to stdout; with
  `pad_escape_width_um` it also prints a `pad escape` preview line. It accepts the
  same input,
  supplement and routing-policy options as `route`, but never routes and
  writes no route, DRC or placement outputs; the score uses the default
  900000 ms budget.
- `-do <file>`: write a Specctra SES.
- `-drc <file>`: write a JSON clearance report. With `-do` the report includes
  the newly routed copper; without it the report checks the input board. The
  report echoes `effective_options.verify_ses` and `verify_ses_ran`; when
  verification ran it also embeds `ses_verification`, and in `--ses` mode it
  reports the reloaded SES DRC with `ses_verification`.
- `--verify_ses <auto|true|false>`: SES verification policy (default `auto`;
  `always`/`never` and the boolean aliases `true`/`false`, `1`/`0`,
  `on`/`off`, `yes`/`no` are accepted). `auto` verifies every routed run:
  a `-drc` or `--ses_report` request reports and gates on verification and
  clean DRC, while a bare `-do` route verifies silently and gates only on
  verification failure, so initial-copper or DFM findings do not change
  pure-route output or exit status. `true`/`always` forces routing and always
  reports and gates on clean DRC; `false`/`never` disables verification. See
  [Independent SES verification](#independent-ses-verification).
- `--ses <file>`: verify an existing SES against `-de` without routing
  (verification-only; rejects `-do`, placement and checkpoint outputs, and
  explicit `--verify_ses true`/`always` or `false`/`never`; the default
  `auto` is accepted).
- `--ses_report <file>`: write the `rurouting-ses-verification/1` JSON report.
  With `--ses` it reports that standalone check; otherwise it routes and
  verifies under the selected policy and requires verification to be enabled
  (`--verify_ses false`/`never` is an error).
- `-mp`, `--router.autorouter.max_passes <n>`: routing passes per negotiation
  round (default 10; 0 removes the pass ceiling).
- `--router.autorouter.max_ripups <n>`: rip-up events allowed per round
  (default 200; 0 removes the cap).
- `--router.autorouter.pass_no_progress_limit <n>`: end a round after this many
  consecutive passes without a newly routed connection (default 1; 0 disables).
- `--router.autorouter.pass_no_ripup_limit <n>`: end a round after this many
  consecutive passes without a rip-up or deferred parallel conflict (default
  1; 0 disables).
- `--router.autorouter.pass_no_improvement_limit <n>`: end a round after this
  many consecutive passes that do not beat the round's best routed count
  (default 0 = disabled).
- `--router.autorouter.cycle_detection <true|false>`: end a round when the
  route, pending set and remaining rip-up budget repeat (default true).
- `--router.autorouter.oscillation_detection <true|false>`: end negotiation
  early when non-improving rounds repeat or alternate their failed-connection
  set (default true). See [router](router.md) for the pattern and resets.
- `--router.autorouter.oscillation_round_limit <n>`: repeated or alternating
  failed sets without improvement that trigger the oscillation stop (default 2;
  0 disables the early stop).
- `--router.autorouter.keep_best_pass <true|false>`: return and optimize the
  best pass state of each round instead of its final pass (default false).
- `--router.autorouter.negotiation_rounds <n>`: negotiated-congestion rounds;
  1 disables negotiation (default 4).
- `--router.autorouter.stagnation_round_limit <n>`: stop when this many
  consecutive negotiation rounds fail to improve the best routed count;
  0 disables the early stop (default 2).
- `--router.autorouter.window_repair_alternates <true|false>`: opt-in; after
  the baseline window repair (and dense-bus repair, when it runs) leaves
  connections open, try deterministic alternate window configurations and
  orderings within a fixed, fairly divided trial budget (default false).
- `--router.autorouter.max_steps <n>`: deterministic per-search A* step limit
  (default 10000000; 0 removes the limit).
- `--router.autorouter.via_cost <n>`: step cost added for a via; orthogonal
  steps cost 10 and diagonal steps 14 (default 80).
- `--router.autorouter.foreign_net_penalty <n>`: extra step cost for crossing
  a foreign net in the soft search (default 200).
- `--router.autorouter.history_step <n>`: history cost added along a failed
  connection's corridor (default 10).
- `--router.autorouter.history_band_pitches <n>`: history corridor half-width
  in grid pitches (default 8).
- `--router.autorouter.present_congestion <true|false>`: enable the opt-in
  present-congestion cost for soft/rip-up searches, optionally with overuse
  history feedback in negotiation rounds; hard search stays legal-only and
  the feature is automatically gated off on dense-bus boards (default false).
  See [router](router.md) for the model and limitations.
- `--router.autorouter.present_congestion_weight <n>`: step cost per unit of
  present-congestion load on a foreign-occupied cell in a soft search; load is
  capped at 16 per cell (default 8).
- `--router.autorouter.present_congestion_history_step <n>`: extra history
  deposited once per present-congested foreign corridor cell per round; 0
  disables the feedback (default 0).
- `--router.autorouter.reachability_budget_cells <n>`: reverse-reachability
  pruning budget in cells; 0 disables pruning (default 100000).
- `--router.autorouter.priority_net_classes <a,b>`: comma-separated net class
  names routed before other classes.
- `--router.optimizer.enabled <true|false>`: post-route optimizer (path
  straightening, via reduction and length improvement).
- `--router.optimizer.max_passes <n>`: optimizer passes (default 2).
- `--router.optimizer.improvement_threshold <pct>`: stop when a pass improves
  the weighted route cost by less than this percent (default 2.5).
- `--router.optimizer.via_penalty_pitches <n>`: via penalty in the optimizer's
  weighted cost, in grid pitches (default 10).
- `--router.optimizer.detour_threshold_percent <pct>`: the optimizer considers
  a connection when its route length exceeds the direct pin-to-pin Manhattan
  distance by this percent (default 50).
- `--router.optimizer.no_via_retry <true|false>`: also try a no-via reroute
  when the current route has vias (default true).
- `-mt`, `--router.max_threads <n>`: speculative routing worker threads; 0
  uses all available cores.
- `-inc`, `--router.autorouter.ignore_net_classes <a,b>`: skip nets in these
  classes. Fixed-input DRC findings that involve an ignored class are reported
  as `ignored_class_violations` rather than blocking the routing hard gate;
  new-copper findings against ignored copper still block. Nets declared
  physical by routing intent keep their fixed-input findings in real
  `violations` even when their class is also listed here.
- `--router.grid_pitch_um <um>`: override the adaptive grid pitch and disable
  the automatic finer-grid retries; the same-grid sequential retry still runs
  when a multithreaded attempt leaves connections unrouted.
- `--router.max_grid_cells_per_layer <n>`: maximum grid cells per layer before
  the pitch is coarsened (default 4000000).
- `--router.autorouter.max_grid_refinements <n>`: maximum automatic finer-grid
  levels below the adaptive pitch; 0 disables them (default 2).
- `--router.autorouter.pad_escape_width_um <um>`: absolute width used by the
  automatic pad-escape neckdown retry. Unset keeps the 90% class-width
  reduction; a set value may go below the narrowest class width and the board
  default width. Profiles use it for the `pin_escape.pad_escape` preview.
- `--router.adaptive_grid_pitch_divisor <n>`: divisor applied to the minimum
  clearance for the adaptive pitch (default 4).
- `--router.adaptive_grid_pitch_min_um <um>`: lower adaptive pitch bound
  (default 25).
- `--router.adaptive_grid_pitch_max_um <um>`: upper adaptive pitch bound and
  the no-clearance fallback (default 100).
- `--router.autorouter.grid_refinement_factor <n>`: pitch factor between
  refinement levels (default 2).
- `--router.autorouter.sequential_retry_enabled <true|false>`: retry the same
  grid sequentially after a multithreaded attempt leaves connections unrouted
  (default true).
- `--router.autorouter.refinement_threads <n>`: worker threads used by
  refinement attempts; 0 uses all available (default 1).
- `--router.copper_to_edge_clearance_um <um>`: board-edge clearance (default
  250 um).
- `--router.plane_as_obstacle <true|false>`: treat planes as obstacles for
  foreign nets (default false).
- `--router.fanout.enabled <true|false>`: pre-place fanout vias for components
  with at least `--router.fanout.min_pins` pins (default false, 12).
- `--router.fanout.min_distance_cells <n>` and
  `--router.fanout.max_distance_cells <n>`: fanout ring distance bounds in grid
  cells (defaults 2 and 16).
- `--router.bga_escape <auto|on|off>`: geometry-based BGA escape/fanout
  (default `off`, opt-in). `auto` detects BGA-like pad arrays from pad geometry alone
  (a component's single-layer SMD pads forming a regular row/column lattice
  with interior pads, at least `--router.bga_escape_min_pads` pads) and escapes
  only those components; `on` additionally forces the radial escape for any
  component-layer group with enough SMD pads; `off` disables the stage. Escape
  places a short stub plus a legal via per pad, outer-ring pads first in the
  most outward direction the exact via/clearance/DFM maps allow, so outer vias
  sit outside the array and inner vias fill adjacent interstitial sites while
  the escape corridors stay open. Generic `fanout` skips pads already handled
  by BGA escape.
- `--router.bga_escape_min_pads <n>`: minimum single-layer SMD pads for a
  BGA-like array (default 16).
- `--diff_pairs <json|file>`, `--diff_pairs_file <file>`: explicit
  `rurouting-diff-pairs/1` metadata; see
  [Differential-pair metadata](#differential-pair-metadata).
- `--router.diff_pair_routing <auto|on|off>` and
  `--router.diff_pair_meander <auto|on|off>`: pair-aware routing (width,
  leader-first ordering, follower guide, gap/coupling report) and shorter-net
  meander equalization; both default to `auto`, which activates only when
  explicit pair metadata is present.
- `--router.teardrops.enabled <true|false>`: add widened teardrop stubs at
  pad-to-trace junctions (default false).
- `--router.teardrops.width_ratio <n>` and
  `--router.teardrops.length_ratio <n>`: teardrop width and length as multiples
  of the trace width (defaults 2 and 2). `min_length_um`, `max_length_um`,
  `min_width_um` and `max_width_um` clamp the geometry; 0 removes that bound.
- `--router.octilinear_style.enabled <true|false>`: optional extra cleanup
  that rewrites final traces into clearance-checked octilinear segments where
  a clear join exists (default false; may lengthen traces or add bends). The
  default 45-degree routing rule does not depend on this flag.
- `--router.octilinear_style.max_iterations <n>`: simplification iterations per
  trace (default 3).
- `--router.attach.copper <true|false>`: opt-in copper-cell mid-trace attach
  for multi-pin nets (default false). Main-round A* may also start on routed
  same-net trace/via copper of the connection's component, and dependency
  tracking makes rip-up, window repair and the optimizer move attached branches
  with their owner. Boards with dense-bus links, guided dense-bus links and
  runs with `octilinear_style` enabled keep pad-only attach. See
  [Router architecture](router.md#routing-algorithm).
- `--angle_restriction <45_degree|90_degree|any_angle>`: board-level angle
  policy for newly routed copper (default `45_degree`). `45_degree` allows
  horizontal, vertical and 45-degree segments; `90_degree` only horizontal and
  vertical; `any_angle` keeps arbitrary-angle shortcuts. Fixed input copper is
  reported but never rewritten.
- `--via_in_pad <true|false>`: allow a via center inside a same-net SMD pad
  (default false).
- `--via_touching_pad <true|false>`: allow via copper to touch same-net SMD pad
  copper (default false).
- `--hole_to_hole_clearance_um <um>`: minimum edge-to-edge drill spacing
  between every pair of vias, including same-net pairs (default 250 um).
- `--hole_clearance_um <um>`: minimum edge-to-edge spacing between a via drill
  and foreign copper (default 250 um; DRC-checked).
- `--via_drills_um <json>`: per-via-padstack drill diameters in micrometres as
  a JSON object, for example `'{"via_pwr":400}'`. DSN padstacks do not carry
  drill data.
- `--default_via_drill_um <um>`: fallback via drill diameter when the input and
  mapping carry no drill value. Missing drill data still reports
  `via_drill_unknown`.
- `--via_dfm_fixed_copper <error|warn|ignore>`: policy for via DFM findings
  that exist entirely in fixed input copper (default `warn`). `warn` reports
  them separately in `fixed_input_violations` and they do not block success;
  `error` counts them as blocking `violations`; `ignore` omits them while a
  diagnostic still reports their count. New-copper via DFM constraints stay
  enforced under every policy.
- `--fixed_copper_nets <json>`: fixed-copper net map for DSN keepout/wire/via
  names, as described under EasyEDA compatibility.
- `--fixed_copper_map <file>`: JSON file containing the fixed-copper net map.
- `--checkpoint_on_best <true|false>`: write a live-best checkpoint when a pass
  or round improves the retained global-best routed count (default false).
- `--checkpoint_interval_ms <n>`: minimum interval between live checkpoint
  writes in milliseconds across passes; when nonzero it also throttles
  `checkpoint_on_best` writes. 0 disables interval throttling and the
  interval-only trigger (default 0).
- `--checkpoint_drc <true|false>`: run and write a DRC report with each
  checkpoint (default false).
- `--checkpoint_output <file>`: live-best SES path; defaults to the `-do`
  output.
- `--checkpoint_drc_output <file>`: live-best DRC path; defaults to the `-drc`
  output.
 - `--router.portfolio.enabled <true|false|auto>`: deterministic portfolio
   racing across router-option variants (default `true` with the `auto`
   policy; `false` keeps the single-route code path and output unchanged).
   Variants run sequentially and the champion is chosen by `(routed
   descending, repair_recovered ascending, route_cost ascending, variant_index
   ascending)`, never by wall time. The baseline variant always runs first and
   only completed variants are eligible; an interrupted race reports the stop
   status while keeping the best completed champion
   (`routing.portfolio.champion_completed`). `true` and `auto` both enable
   racing; the resolved policy is echoed as `portfolio_policy`.
 - `--router.portfolio.auto <true|false>`: auto-gate the G-Cell variant when
   racing (default `true`). Auto runs the baseline first, then launches G-Cell
   only when structural baseline evidence (connections, pads, fine-grid area,
   passes, dense-bus crossing links) says the board is hard and safe; it skips
   wide crossing dense-bus, easy/small, over-worked, high-pin-count and
   excessive-pass large boards. Small boards that needed at least 15 baseline
   passes lift only the candidate's `min_connections`/`min_grid_cells`
   small-board thresholds (the shared `gcell_auto_gate` keeps wide-bus and
   coarse-plan cost gates). `false` is always mode and
   races every selected variant; `auto=true` with `enabled=false` is rejected.
 - `--router.portfolio.variants <a,b>`: ordered variant names; must start with
   `baseline` (default `baseline,gcell`). `baseline` runs the configured options
   with the opt-in G-Cell corridor planner disabled; `gcell` enables it.
   Unknown names and duplicates are rejected.
 - `--router.portfolio.max_variants <n>`: maximum variants run per route, 1-8
   (default 4). Later entries are dropped deterministically and reported as
   `routing.portfolio.variants_truncated`.
- `--router.placement.enabled <true|false>`: enable router-guided placement
  micro-adjustment before the final route (default false).
- `--router.placement.fixed_components <a,b>`: extra immovable component
  references, in addition to DSN/KiCad-locked placements.
- `--router.placement.movable_components <a,b>`: optional allowlist of movable
  components; one of these with more than `max_movable_pins` pins is still
  movable. When empty, every non-fixed component with at most
  `max_movable_pins` pins is eligible.
- `--router.placement.max_movable_pins <n>`: automatic-mode pin guard; larger
  components stay in place unless listed in `movable_components` (default 40;
  0 disables the guard).
- `--router.placement.radius_um <um>`: maximum distance from a component's
  original position (default 200; must be at least `step_um`).
- `--router.placement.step_um <um>`: translation step for candidate positions
  (default 100).
- `--router.placement.rotations <deg,deg>`: optional rotation offsets in
  degrees relative to each component's original orientation; empty means
  translations only (the default).
- `--router.placement.max_candidates <n>`: route-evaluated candidate moves per
  greedy round (default 8).
- `--router.placement.max_rounds <n>`: greedy rounds; at most one component is
  moved per round (default 2).
- `--router.placement.evaluation <quick|full>`: candidate routing mode
  (default `quick`; `full` reuses full candidate routes as the final result).
- `--router.placement.time_budget_ms <n>`: budget for the candidate search
  stage; 0 disables the search-specific budget (default 0).
- `--placement_report <file>`: write the placement search JSON report; requires
  placement search.
- `--adjusted_dsn <file>` / `--adjusted_pcb <file>`: write copies of the input
  DSN / KiCad PCB with accepted placement moves applied; they copy the inputs
  unchanged when the original placement is kept.
- `--router.gpu.enabled <true|false>`: request GPU obstacle-map rasterization
  when built with the `gpu` feature (default true in the default build;
  `false` forces CPU). `true` follows `gpu.policy`.
- `--router.gpu.policy <auto|always|off>`: map rasterization policy (default
  `auto`). `auto` keeps the first `gpu_min_builds` map builds on the CPU and
  attempts the GPU only for later rebuilds whose size is inside
  `gpu_auto_min_elements..gpu_auto_max_elements`; `always` attempts every
  eligible build for A/B comparison; `off` never uses the GPU.
- `--router.gpu.min_builds <n>`: map builds kept on the CPU before the auto
  policy may attempt the GPU (default 8; 0 makes the first build eligible).
- `--router.gpu.auto_min_elements <n>` and
  `--router.gpu.auto_max_elements <n>`: auto-policy size window in layer-cells
  (defaults 1000000 and 20000000; the upper bound is also capped by
  `gpu.max_elements`).
- `--router.gpu.adapter <name>`: select an adapter whose name contains this
  text, or `auto` (default auto).
- `--router.gpu.backend <auto|vulkan|dx12>`: GPU backend selection (default
  auto).
- `--router.gpu.max_elements <n>` and `--router.gpu.max_tiles <n>`: GPU
  layer-cell and work-tile ceilings (defaults 40000000 and 4000000).
- `--router.gpu.search_enabled <true|false>`: master switch for GPU hybrid
  search (default true). `false` forces the policy off; an explicit `true`
  without `--router.gpu.search_policy` keeps the legacy meaning `always`.
  The search requires the `gpu` feature and enabled GPU map rasterization
  (`gpu_enabled=true`, `gpu_policy` other than `off`).
- `--router.gpu.search_policy <auto|always|off>`: GPU hybrid search scheduling
  policy (default `auto`). `auto` runs the exact GPU reverse cost-to-go field
  only on boards with at least 2500000 grid layer-cells or 40 connections, so
  small boards are skipped before engine initialization; the gate is evaluated
  per route attempt/grid, so refined or retried levels below the threshold are
  skipped too (merged stats may report `auto_skipped` next to enabled
  attempts). `always` attempts every search above `gpu_search_min_nodes`;
  `off` disables it. Contradictory
  explicit combinations (`search_enabled=false` with `auto`/`always`, or
  `search_enabled=true` with `off`) exit with code 2. Active
  present-congestion cost and coarse G-Cell guidance always fall back to CPU
  A*, including under `auto`.
- `--router.gpu.search_min_nodes <n>`: CPU A* node threshold before a search
  may switch to the GPU field (default 400000; the `auto` policy keeps it at
  400000 because higher thresholds lose most of the node savings).
- `--router.gpu.search_mode <prune|path>`: GPU search hand-off mode (default
  `prune`): `prune` returns the exact cost-to-go field and optimal bound to the
  continuing CPU A*, which keeps its heuristic, tie order and parent pointers and
  therefore the CPU path; `path` extracts the route from the field (experimental;
  its fixed tie order can differ from CPU A*).
- `--router.gcell.enabled <true|false>`: opt-in coarse G-Cell corridor
  guidance (default false). With `false` the planner is not called and the
  routing output is identical to a build without G-Cell; `routing.gcell` is
  `null` and the `gcell_*` option echo fields report defaults.
- `--router.gcell.pitch_um <um>`: explicit coarse pitch (default adaptive
  0.5 mm, or 1.0 mm when the cell budget or reference track pitch requires it).
- `--router.gcell.target_cells <n>` and `--router.gcell.max_cells <n>`:
  adaptive 0.5 mm cell budget (default 20000) and hard per-layer coarse-cell
  cap (default 65536); the pitch grows by 1.5x until both fit.
- `--router.gcell.max_iterations <n>`: coarse PathFinder sweeps (default 4).
- `--router.gcell.present_weight <n>`, `--router.gcell.history_weight <n>`:
  present-congestion and history weights per overflowing coarse unit (defaults
  60 and 40).
- `--router.gcell.via_cost <n>` and `--router.gcell.bend_cost <n>`: coarse
  via transition and per-turn costs (defaults 20 and 2).
- `--router.gcell.corridor_dilation <n>`: corridor near-ring radius in coarse
  cells (default 1; 0 disables the ring).
- `--router.gcell.off_penalty_factor <n>`: multiplier for the off-corridor
  per-coarse-cell-entry penalty `clamp(round(10 * factor * G / p_fine), 20,
  2000)`; the near ring pays half (default 0.5).
- `--router.gcell.layer_agnostic <true|false>`: ignore corridor layer masks so
  guidance biases plan-view topology only (default false: layer-specific
  corridors).
- `--router.gcell.min_corridor_cells <n>`: skip guides whose coarse path spans
  fewer than this many cells (default 0 = guide every mapped connection).
- `--router.gcell.guide_bus_links <true|false>`: guide dense-bus and
  layer-biased links (default true; their lane/via guides still win).
- `--router.gcell.capacity_scale_permille <n>`: multiplies the estimated coarse
  capacity (default 1000).
- `--router.gcell.max_expansions <n>` and
  `--router.gcell.max_expansions_per_connection <n>`: deterministic coarse A*
  expansion budgets (defaults 20000000 and 200000; 0 per-connection means
  unlimited); exhaustion keeps the best snapshot and reports
  `budget_exhausted`.
- `--router.gcell.max_guided_rounds <n>`: number of negotiation rounds that
  apply coarse corridors (default 0 = every round).
- `--router.gcell.gate_wide_bus <true|false>`: skip G-Cell planning on boards
  with at least 8 crossing dense-bus links (default true; `0496`, `0033`).
- `--router.gcell.min_connections <n>` and `--router.gcell.min_grid_cells <n>`:
  small-board gate; skip planning when connections are below
  `min_connections` (default 24) and fine-grid cells are below `min_grid_cells`
  (default 3000000); `0` disables either condition.
- `--router.gcell.max_plan_iterations <n>`: cost gate; drop guides when coarse
  negotiation exceeds this many iterations, does not converge or exhausts its
  budget (default 2; 0 disables the gate).
- `--router.gcell.repair_guidance <true|false>`: allow coarse guidance in
  last-mile window and dense-bus repairs (default false; soft/rip-up, optimizer
  and neckdown recovery never use it).
- With `--router.gcell.enabled=true` the CLI prints a `gcell:` summary line
  after routing (grid, mapped/corridor/skipped counts, iterations, overflow,
  convergence and base cost). MCP accepts the same options as `gcell_*` route
  arguments, echoes them in `requested_options`/`effective_options` and reports
  the statistics in `routing.gcell`.
- `--gui.enabled=false`, `--api_server.enabled=false` and
  `--mcp_server.enabled=false` are accepted for compatibility. The GUI and a
  general-purpose REST API are not implemented.
- `rurouting hello`: smoke-test command used by the image recipe.

When adaptive grid refinement has attempted or skipped levels, the CLI prints
`refinement: A attempted, B accepted, C skipped`. Each target pitch is searched
upward to the finest whole-micrometre pitch under
`max_grid_cells_per_layer`, so a capped nominal target can still yield a
feasible intermediate level. An explicit `--router.grid_pitch_um` disables
those finer-grid retries but keeps the same-grid sequential retry. With
the optional octilinear cleanup
enabled, a changed result prints
`style: N trace(s) rewritten with octilinear segments`.
When GPU hybrid search has attempts, is effectively enabled under an explicit
`always` policy, or records an unavailable reason, the CLI prints one bounded
`gpu search: enabled=..., policy=..., mode=..., N attempt(s), F field(s),
P prune(s), R path(s), U upload(s), B fallback(s), T ms reasons [...]` line;
the default `auto` policy prints nothing when it skipped a board or made no
attempt, and `off`/`search_enabled=false` runs print nothing.
Fixed input traces outside the active angle rule print a `fixed copper:`
warning; missing DSN drill data prints a `via drill data is missing` warning.
Fixed-copper map conversions print `fixed copper: ...`; unknown or unconvertible
keys print a warning. `-drc` writes a JSON report containing `violations`,
`fixed_input_violations`, `ignored_class_violations`, `diagnostics`,
`fixed_copper` and the DRC `effective_options`. Blocking `violations` entries
carry `fixed_input`, `component`/`pin` (and `component2`/`pin2`),
`same_footprint` and `placement_fixable`; the report also has top-level
`new_copper_violations`, `fixed_input_clearance_violations`,
`same_footprint_violations` and `placement_fixable_violations` counts over
blocking `violations`. Only blocking `violations` make
the command exit nonzero. With `-inc`, fixed-input findings that involve an
ignored class move to `ignored_class_violations` instead of failing the
command.

Checkpoint files are written to a sibling temporary file, synced and renamed
atomically; a `<output>.status.json` sidecar records status, round, pass,
routed/connections, elapsed time, `updated_at` and DRC violations. The CLI
prints one bounded `checkpoint:` line per write. The CLI has no graceful-stop
signal: `SIGINT` terminates the process as before, but the last valid
checkpoint remains usable. Graceful stop is an async HTTP job operation.

### Independent SES verification

The route-time DRC checks the in-memory board and routed objects; the
independent verifier re-reads the serialized SES and checks it against the
original design. It runs by default (`verify_ses=auto`) on every routed run:

- `--verify_ses` selects the policy. `auto` (default) verifies every routed
  run. With `-drc` or `--ses_report` the result is reported and the command
  gates on verification and clean DRC; a bare `-do` route verifies silently (no
  extra stdout/stderr, SES bytes unchanged) and gates only on verification
  failure, so DRC findings such as the 0496 DFM findings below do not change
  pure-route output or exit status. `true`/`always` forces routing even
  without `-do` and always reports and gates on clean DRC; `false`/`never`
  disables verification and restores the pre-verification output shape.
- Verification re-reads the SES written by `-do` (or the in-memory
  serialization when `-do` is not supplied). It reloads the original design
  from `-de`, parses the SES with the `src/ses.rs` reader, applies the SES
  placement to reconstruct placement-search moves, classifies pre-existing
  board copper versus newly routed copper one-to-one, and runs the exact DRC
  engine with the same resolved DFM, copper-to-edge, fixed-copper map,
  `ignore_net_classes` and routing-intent options as the route. It then
  compares the reloaded placement, routed wires/vias, `library_out` padstacks
  and DRC report (violation multisets, category counts, `items_checked` and
  `fixed_input_dfm_findings`) with the in-memory route. A structural mismatch
  or DRC disagreement fails the command; verification does not change routing
  or the emitted SES bytes.
- `--ses <file>` verifies an existing SES against `-de` without routing. There
  is no in-memory route to compare, so this mode reports the independent
  structural, placement, fixed/routed-copper and exact DRC checks only
  (`drc.agreement` and `drc.in_memory` are null). It exits nonzero when
  verification fails or the reloaded SES DRC has blocking violations.
- `--ses_report <file>` writes the structured JSON report; `-drc` embeds the
  same object as `ses_verification` and echoes `effective_options.verify_ses`
  (the policy) and `verify_ses_ran` (`true` when verification ran). The DRC
  report echoes the policy even when verification did not run, for example
  `-drc` alone reports `auto` with `verify_ses_ran: false`. With
  `--verify_ses false`/`never`, route, SES and DRC output keep the
  pre-verification shape.
- MCP `route` verifies by default (`verify_ses=auto`) because its result
  always includes DRC: `ses_verification` is returned, `success` requires
  verification to pass, and `reason_codes` include `ses_verified` or the
  failure/mismatch codes. Pass `verify_ses: false` (or `"never"`) to skip
  verification, or `true`/`"always"` to force routing and reporting without
  outputs. `drc` with `ses`/`ses_text` always verifies and reports
  `effective_options.verify_ses: "always"` with `verify_ses_ran: true`.
  Requested and effective options echo the policy as `auto`, `always` or
  `never`.

In `--ses` mode `-drc <file>` writes the reloaded SES DRC report (with
`ses_verification`), and the command rejects `-do`, placement and checkpoint
outputs. The report's `counts` and `mismatches` cover header (`base_design`,
resolution, session name), placement, fixed/routed copper (`wire_*`/`via_*`
and protect markers), `library_out` padstacks and DRC agreement. `moved_places`
lists placement changes relative to the input design: they are valid
placement-search moves when they match the in-memory post-placement board and
are mismatches otherwise. Fixed copper is matched to SES wires/vias by net,
layer, width and points (wires) or net, padstack and center (vias); only the
unmatched SES copper is passed to DRC as new copper, so pre-existing copper is
not counted twice even when it is unprotected. A changed or missing fixed-copper
entry is reported, and in `--ses` mode a changed entry is also treated as
copper the session adds to the original board. Side flips are reported and not
reconstructed. The exact geometry checks are the same `src/drc.rs` engine used
by routing: independence is from routing state and the SES round-trip, not a
second DRC implementation. Verification CPU measured 0-13 ms standalone over
the D2, D3-A, D3-B, D3-C `0473` and `0496` samples (about 13 ms for `0473`
and 10 ms for the `0496` fan SES); route-time auto-vs-never CPU deltas were
within scheduler noise (-0.14 s to +12 ms), and SES bytes and exit status stayed
identical. Because the verifier applies the same resolved DFM
options as the route, a dense via field can report via-hole clearance findings
that KiCad's default DRC does not; for example the 0.4.0 `0496` SES reports
`hole_clearance` findings at the default 250 um and none with
`--hole_clearance_um 0`. That is a DFM policy difference, not a serializer
drift; route-time verification still checks agreement with the in-memory DRC.

### Placement micro-adjustment search

`--router.placement.enabled true` refines the *existing* placement with small
router-judged moves before the final route. It is not a global placer and
preserves the macro placement plan:

- locked DSN placements (`(lock_type position)`), KiCad `(locked yes)`
  footprints imported from a supplemental `.kicad_pcb`, and references in
  `fixed_components` never move;
- in automatic mode, components with more than `max_movable_pins` pins stay
  in place unless they are named in `movable_components`;
- each moved component stays within `radius_um` of its original position;
  candidates are translations only unless `rotations` is set, and side flips
  are never attempted;
- at most one component is accepted per round, so a default run moves at most
  `max_rounds` (2) components;
- the original placement and routing are kept unless the final full route
  strictly improves the lexicographic objective: unrouted connections, router
  DRC violations, combined routed cost (Euclidean wirelength plus 2 mm per
  via), then displacement.

Candidate translations are generated on the `step_um` lattice inside the
radius and ranked by net half-perimeter wirelength change (components touching
baseline-unrouted nets are tried first). Every candidate is legalized before
routing: pads must stay inside the board with the copper-to-edge clearance, and
must keep clearances to other pads, keepouts, fixed traces and fixed vias;
same-net pads of different components must not overlap. Components whose nets
already carry traces or vias are skipped because placement search never moves
fixed copper. Footprint keepouts are treated as fixed obstacles; a component
whose pads would overlap a footprint keepout cannot pass the legality gate, so
such parts normally stay in place.

`evaluation=quick` (default) routes candidates with a bounded probe (one
negotiation round, no refinement, sequential retry or optimizer, at most four
passes), then re-routes the selected placement with the full options and keeps
the original result if it is not strictly better. `evaluation=full` routes each
candidate with the full options and reuses the accepted candidate route; its
probes also score DRC, while quick probes compare unrouted count, weighted cost
and displacement. The final full route is always compared with the baseline on
unrouted count, router DRC, weighted cost and displacement. The candidate
search stage is bounded by `time_budget_ms` (0 = no extra limit;
an MCP server job budget still applies). Placement search cannot be combined
with checkpointing.

Example:

```bash
rurouting -de board.dsn+board.kicad_pro+board.kicad_pcb \
  -do board.ses -drc board.drc.json \
  --router.placement.enabled true \
  --router.placement.fixed_components J1,U1 \
  --router.placement.movable_components R1,R2,C1 \
  --router.placement.max_movable_pins 40 \
  --router.placement.radius_um 200 --router.placement.step_um 100 \
  --placement_report board.placement.json \
  --adjusted_dsn board.adjusted.dsn \
  --adjusted_pcb board.adjusted.kicad_pcb
```

The report records fixed/locked/configured/movable/skipped components,
effective placement options, baseline and final metrics, moved components
(`from`/`to` in KiCad millimetres and rotation degrees), `baseline_profile`,
every trial with proxy delta, per-trial `static_delta` (candidate minus
baseline: connections, airwire HPWL/MST, estimated foreign crossings, peak
10 mm pins, layout-score percent and risk/escape transitions) and probe
metrics, `selected_placement`, `fallback_to_baseline`, displacement and timing
fields. `wirelength_mm` is Euclidean routed wirelength and `via_penalty_um`
documents the 2 mm per-via cost in the objective.
`--adjusted_dsn` and `--adjusted_pcb` patch
only moved placements; when the original placement is kept they copy the input
files. The adjusted PCB carries the accepted footprint positions/rotations for
KiCad and for scoring harnesses that convert SES output against the adjusted
board.

## MCP server

`rurouting mcp` speaks newline-delimited JSON-RPC 2.0 over stdio.
`rurouting mcp --http <address>` serves a stateless, JSON-only MCP 2025-06-18
Streamable HTTP endpoint at `POST /mcp` (alias `POST /v1/mcp`), plus
`GET /health` and `GET /.well-known/agent.json`. The hosted server also
exposes the separate synchronous `POST /layout-feedback` endpoint and
route-only async `/jobs` with route artifacts. Both transports expose the five
routing/review tools (`route`, `drc`, `inspect`, `layout_profile`, `review`)
and the six job tools (`job_submit`, `job_status`, `job_stop`, `job_cancel`,
`job_artifacts`, `job_artifact`). Routing/review results use the shared
`rurouting-agent/1` envelope; job tools return the shared job snapshot (a
completed job's `result` carries the route envelope and manifest). `route`
verifies by default (`verify_ses=auto`) and accepts
`ses_verification_output`; `verify_ses: false`/`never` disables verification.
`drc` accepts an SES to verify through `ses` (path) or `ses_text` (inline); see
[Independent SES verification](#independent-ses-verification). The full agent
contract is in [Agent routing](agent.md).

### Configuration

The server starts with built-in defaults and accepts an optional
`rurouting-server/1` JSON file:

```json
{
  "schema": "rurouting-server/1",
  "http": "127.0.0.1:8765",
  "max_connections": 16,
  "max_body_bytes": 33554432,
  "max_header_bytes": 65536,
  "socket_timeout_seconds": 30,
  "max_active_jobs": 2,
  "max_queue_length": 4,
  "max_total_threads": 16,
  "max_total_memory_mb": 8192,
  "max_job_time_budget_ms": 600000,
  "default_job_time_budget_ms": 300000,
  "log_level": "info",
  "log_progress_interval_ms": 60000,
  "max_retained_jobs": 256,
  "artifact_dir": "/var/lib/rurouting/artifacts"
}
```

```bash
rurouting mcp --http 127.0.0.1:8765 --config server.json --max-active-jobs 1
```

CLI flags override the file. The file and CLI values are strictly validated:
unknown keys, wrong types, unsupported `schema` values and a default budget
above the maximum are rejected. `RURUTING_MCP_TOKEN` remains an environment
variable and is never read from configuration. `artifact_dir` (or
`--artifact-dir <path>`) sets the hosted route-artifact root and enables
route artifact jobs; see
[Agent routing](agent.md#hosted-route-jobs-and-artifacts). `http` in the file
or `--http` selects HTTP; with neither the server uses stdio. Built-in HTTP
defaults are 32 connections, 32 MiB bodies, 64 KiB headers and 30 s socket
timeouts; the corresponding fields override them. HTTP and job CLI options
are listed by `rurouting mcp --help`.

### Server logging

Server logs are written to stderr, never stdout, so stdio JSON-RPC stays
clean. `log_level` (default `info`) controls route-job lifecycle messages: at
`info` the server logs when a job is accepted or queued, when it starts with a
compact effective-settings summary (including the effective `log_level`),
phase changes, and the terminal result
(`completed`, `partial`, `cancelled` or `failed`) with routed/connections,
unrouted count, DRC violations, GPU use and fallback, elapsed time and output
paths. During an active routing phase, `info` also emits a bounded heartbeat
on round changes and at most once per `log_progress_interval_ms` (default
60000; 0 disables the time-based heartbeat). `debug` adds one line per
changed `(round, pass)` and one round-end line with `stopped_by`, `passes`,
`end_routed` and `best_routed`; `trace` logs every progress event once. A
phase-change line is never repeated at a higher verbosity. Synchronous
`/mcp` route calls use a `[route]` label and
asynchronous `/jobs` jobs use `[job <id>]`; both follow the same level
thresholds. `info` also logs each checkpoint write with bounded status,
routed/connections, round/pass and checkpoint path metadata. `error` and `warn`
stay quiet for normal lifecycle messages. Logs never include authentication
tokens or inline design text.

### Resource limits and jobs

`max_active_jobs` and `max_queue_length` bound running and waiting route jobs.
A shared thread budget (`max_total_threads`) is reserved per job; a job cannot
exceed the server ceiling and waits when no worker budget is free.
`max_retained_jobs` (default 256) bounds the in-memory finished-job history;
`/health` reports `retained_jobs`, `max_retained_jobs`, the `artifacts` and
`layout_feedback` capabilities (including `layout_feedback_endpoint`),
`artifact_dir_configured`, and the fixed `max_job_config_bytes` (1 MiB) and
`max_server_config_bytes` (64 KiB) limits. Route artifact files under
`artifact_dir` persist until the operator removes them; they are not pruned
with job history. `max_total_memory_mb` is a soft admission budget: active
jobs reserve their effective budget, and a deterministic grid/search preflight
rejects a job whose estimated working set exceeds its effective
`memory_budget_mb`. It is not an OS-enforced memory limit. Time budgets are
resolved from built-in defaults through server default/maximum caps to the job
request, and every clamp, default or fallback is reported in `diagnostics`.
`time_budget_ms` on a route job covers execution after admission, not queue
waiting. `POST /layout-feedback` and the synchronous MCP tools bypass route job
admission, workers and queue limits; see
[Agent routing](agent.md#hosted-layout-feedback).

`route` accepts either the existing inline arguments or `job_config` pointing
to a bounded `rurouting-job/1` JSON file (maximum 1 MiB). The forms are
mutually exclusive. Job files reuse route option names and add `design`,
`output`, `drc_output`, `include_session`, `manifest_output`,
`checkpoint_output`, `checkpoint_drc_output`, `placement_report_output`,
`adjusted_dsn_output`, `adjusted_pcb_output`, `time_budget_ms` and
`memory_budget_mb`; relative paths (including `fixed_copper_map` and the
placement output paths) resolve from the job file directory,
`fixed_copper_nets` and `via_dfm_fixed_copper` use the route option names,
unknown fields and unsupported schema versions are rejected, and credentials
do not belong in the file.

```json
{
  "schema": "rurouting-job/1",
  "design": "board.dsn",
  "output": "board.ses",
  "drc_output": "board.drc.json",
  "max_threads": 8,
  "time_budget_ms": 300000,
  "memory_budget_mb": 2048,
  "max_passes": 10,
  "max_ripups": 200,
  "pass_no_progress_limit": 1,
  "pass_no_ripup_limit": 1,
  "pass_no_improvement_limit": 0,
  "cycle_detection": true,
  "oscillation_detection": true,
  "oscillation_round_limit": 2,
  "keep_best_pass": false,
  "negotiation_rounds": 4,
  "stagnation_round_limit": 2,
  "window_repair_alternates": false,
  "max_grid_cells_per_layer": 4000000,
  "max_grid_refinements": 2,
  "max_steps": 10000000,
  "via_cost": 80,
  "optimizer_detour_threshold_percent": 50,
  "adaptive_grid_pitch_divisor": 4,
  "fanout_max_distance_cells": 16,
  "bga_escape": "auto",
  "bga_escape_min_pads": 16,
  "teardrop_width_ratio": 2,
  "octilinear_max_iterations": 3,
  "angle_restriction": "45_degree",
  "via_in_pad": false,
  "via_touching_pad": false,
  "hole_to_hole_clearance_um": 250,
  "hole_clearance_um": 250,
  "gpu_backend": "auto",
  "gpu_max_elements": 40000000,
  "gpu_policy": "auto",
  "gpu_min_builds": 8,
  "gpu_auto_min_elements": 1000000,
  "gpu_auto_max_elements": 20000000,
  "gpu_search_enabled": true,
  "gpu_search_policy": "auto",
  "gpu_search_min_nodes": 400000,
  "gpu_search_mode": "prune",
  "optimizer_enabled": true,
  "fanout_enabled": false,
  "diff_pair_routing": "auto",
  "diff_pair_meander": "auto",
  "teardrops_enabled": false,
  "plane_as_obstacle": false,
  "gpu_enabled": true,
  "octilinear_style_enabled": false,
  "copper_attach": false,
  "gcell_enabled": false,
  "gcell_layer_agnostic": false,
  "gcell_off_penalty_factor": 0.5,
  "checkpoint_on_best": false,
  "checkpoint_interval_ms": 0,
  "checkpoint_drc": false,
  "checkpoint_output": "board.live.ses",
  "checkpoint_drc_output": "board.live.drc.json",
  "portfolio_enabled": true,
  "portfolio_auto": true,
  "portfolio_variants": ["baseline", "gcell"],
  "portfolio_max_variants": 4,
  "placement_enabled": false,
  "placement_fixed_components": ["J1", "U1"],
  "placement_movable_components": [],
  "placement_max_movable_pins": 40,
  "placement_radius_um": 200,
  "placement_step_um": 100,
  "placement_rotations": [],
  "placement_max_candidates": 8,
  "placement_max_rounds": 2,
  "placement_evaluation": "quick",
  "placement_time_budget_ms": 0,
  "placement_report_output": "board.placement.json",
  "ignore_net_classes": ["SKIP"]
}
```

All route options listed in the CLI section—including the cost model,
optimizer, adaptive grid/refinement, fanout, teardrop, octilinear, checkpoint
and GPU policy fields, placement search, and angle and via DFM fields—are
accepted with the same names in job files; the example shows a representative
subset. `adjusted_dsn_output` and `adjusted_pcb_output` require a file-based
`design` containing a `.dsn` and a supplemental `.kicad_pcb` respectively.
`routing-intent.json` can be part of the `design` string or a sibling of the
design; a `routing_intent` object in the job file is also accepted (but not
combined with file/sibling intent). `diff_pairs` (inline `rurouting-diff-pairs/1`
object) or `diff_pairs_file` (path resolved from the job file directory) supply
explicit differential-pair metadata; `bga_escape`, `bga_escape_min_pads`,
`diff_pair_routing` and `diff_pair_meander` use the same names as on the CLI.

Portfolio racing is exposed on `route` as `portfolio_enabled`, `portfolio_auto`,
`portfolio_variants` and `portfolio_max_variants` (job files use the same
names). `portfolio_enabled` is true by default with the auto policy and accepts
a boolean or `"auto"`; `portfolio_auto` defaults to true and `false` runs the
always race. `requested_options` echoes those fields; `effective_options` adds
`portfolio_policy` (`off`, `auto` or `always`) and
`portfolio_selected_variants`, the ordered deduplicated variant list after
`max_variants` truncation. When enabled, `routing.portfolio` reports
`variants_configured`, `variants_truncated`, `variants_run`,
`variants_skipped`, `auto_mode`, `auto_skip_reason`, `winner`,
`winner_index`, `champion_completed`, `stop_reason`, `total_elapsed_ms`,
`total_nodes`, `total_gpu_maps` and a `variants` array whose entries carry
`index`, `name`, `routed`, `connections`, `repair_recovered`, `route_cost`,
`status`, `nodes`, `passes`, `gpu_maps`, `elapsed_ms` and `gcell`; it is
`null` when disabled. Top-level `routing` counters (`routed`, `nodes`,
`passes`, `gpu_maps`, optimizer counters, `rounds`, `gcell`) describe the
champion variant; `routing.portfolio.total_*` sums the attempted variant
work. The `portfolio_summary` diagnostic carries the winner, variant count,
total work, race stop reason and auto skip reason.
  Each variant and the portfolio totals also carry GPU hybrid-search counters
  (`gpu_search_enabled`, `gpu_search_searches`, `gpu_search_fields`,
  `gpu_search_routes`, `gpu_search_pruned`, `gpu_search_fallbacks`,
  `gpu_search_ms`; totals use the `total_gpu_search_*` prefix) so a G-Cell
  candidate's coarse-guidance fallback is visible next to the baseline's
  GPU work; `gpu_search_ms` is diagnostic and never used for selection.

### Execution lifecycle

`time_budget_ms` is a total wall-clock budget checked at safe boundaries
between search batches, passes, negotiation rounds, refinement attempts,
optimizer passes and DRC/output stages. When it expires, `route` returns the
best complete snapshot reached so far with `status: "partial"`, final
counters, unrouted connections, DRC information (unless cancelled) and
`requested_options`/`effective_options`; requested outputs contain that
snapshot. A route is successful only when `status` is `completed`,
`routing.unrouted` is empty and `drc.violations` is empty; fixed-input via DFM
findings live in `drc.fixed_input_violations` and do not block success under
the default `via_dfm_fixed_copper: "warn"` policy. `success` reflects that
rule. Cancellation returns `status: "cancelled"` with the best snapshot
and skips DRC/output writing. Failure remains an `isError: true` tool result.
Negotiation also stops early after `stagnation_round_limit` consecutive rounds
without improvement (default 2; 0 disables it); that stop is reported as
`routing.negotiation_stopped: "stagnation"` and a `negotiation_stagnated`
diagnostic with the rounds used and best routed count.
Oscillation detection can stop negotiation earlier on a spinning failed set:
`routing.negotiation_stopped: "oscillation"` carries the pattern, match count
and failed-set size in `routing.oscillation` plus a `negotiation_oscillated`
diagnostic. Window and dense-bus repairs report
`routing.window_repair_recovered`, `routing.window_repair_alternate_recovered`,
`routing.window_repair_variants` and `routing.dense_bus_recovered`; see
[router](router.md) for the repair stages and defaults.

A graceful stop is separate from cancellation. `POST /jobs/<id>/stop` sets
`stop_requested`: a queued job leaves the queue without running, and a running
job stops at the next safe boundary, retains the global-best snapshot, runs
DRC, writes the configured `output`/`drc_output`, and returns `status:
"partial"` with `stop_reason: "user_stop"` and populated `wrote`. Repeating
stop or stopping an already-terminal job is a no-op. Hard cancellation keeps
its no-output semantics and takes priority over stop; stop takes priority over
the time-budget deadline. The CLI has no stop endpoint, and stdio
`notifications/cancelled` remains hard cancellation. A time-budgeted snapshot
reports `stop_reason: "time_budget"`, a hard-cancelled result reports
`"cancelled"`, and a completed route reports null.

`angle_restriction` defaults to `45_degree` for every newly routed segment.
A* path construction, optimizer candidates, fanout stubs and every serialized
snapshot (completed, time-budget partial, graceful stop and checkpoints) obey
the rule; `90_degree` restricts search to orthogonal moves and
axis-aligned simplification, while `any_angle` keeps arbitrary-angle
shortcuts. Fixed input traces outside the selected rule are counted in
`effective_options.fixed_non_octilinear_copper` and reported with the
`fixed_non_octilinear_copper` diagnostic; they are never rewritten. If
connections remain unrouted under a non-`any_angle` rule, the result includes
`angle_restriction_unrouted`. `octilinear_style_enabled` is an additional
best-effort cleanup pass, not a prerequisite for 45-degree output; hard
cancellation still skips cleanup and writes no output. The optimizer remains
completed-only; a partial or stopped route reports `optimizer_skipped_partial`
and `effective_options.optimizer_applied: false`, while
`effective_options.octilinear_applied` reflects whether cleanup ran.

`copper_attach` (CLI `--router.attach.copper`) is an opt-in multi-pin
extension that lets main-round A* start on routed same-net trace or via copper
of the connection's component, not just on component pin pads. Each attached
route records its owning route and join cell; rip-up expands to transitive
dependents, window repair includes them in its window, the optimizer skips a
route with copper-attached children, and the final gate drops any branch whose
owner copper no longer covers its join cell instead of emitting stranded
copper. Dense-bus boards (any `bus_group` or `bus_crossing` link), guided
dense-bus links and runs with `octilinear_style_enabled=true` keep the existing
pad-only attach. `requested_options` echoes `copper_attach`;
`effective_options.copper_attach` is true only when it is requested and not
combined with `octilinear_style_enabled`. Default false; the feature is
evaluated in [Benchmarks and performance](benchmarks.md).

When a completed route still leaves connections unrouted, the router makes one
automatic pad-escape retry. By default it reroutes with the widths of the
affected net classes reduced by 10% (never below the narrowest class width);
`pad_escape_width_um` sets an absolute escape width instead, which may go
below the narrowest class width and the board default width for controlled
local escapes. It then widens every trace segment back to the nominal class
width wherever that width remains legal. Only pad-escape or other locally
unavoidable segments keep the reduced width, so a reduced trace stays local
to the escape instead of becoming a board-wide width policy. The retry uses
the current angle, via-DFM and grid-refinement options
without enabling via-in-pad; it skips fanout, teardrops and octilinear style
cleanup, and keeps raw grid points for `any_angle`. It starts only from a
completed route, and a stop, cancel or time budget during the retry sets the
result status accordingly. The CLI prints
`neckdown: N trace(s) keep a reduced pad-escape width`; the trace objects carry
their individual widths.

The same-grid sequential retry, finer-grid refinement levels and pad-escape
retry run only after the negotiation rounds finish. If `time_budget_ms` expires
inside those rounds, the router returns the best snapshot before those fallback
stages and adds a `fallback_skipped_time_budget` diagnostic; raise the budget
if they should run. When the pin-escape preflight finds connections with no
passable source/target cell, that diagnostic also reports how many unrouted
connections cannot be started at the current grid. The skipped same-grid
retry, finer-grid refinement and pad-escape neckdown may still recover some,
so raise the budget if those fallback stages should run.

Via DFM defaults are `via_in_pad: false`, `via_touching_pad: false`,
`hole_to_hole_clearance_um: 250` and `hole_clearance_um: 250`. With the first
two disabled, via placement rejects centers inside same-net SMD pads and via
copper touching same-net SMD pad copper; `hole_to_hole_clearance_um` keeps
drill holes separated for every via pair, including same-net pairs. DSN
padstacks normally carry copper shape but no drill, so DSN inputs can supply
`via_drills_um` per padstack or `default_via_drill_um`; KiCad projects read
`via_drill` from net classes and KiCad JSON via definitions carry `drill` when
present. DRC includes `via_in_pad`, `via_touching_pad`, `hole_to_hole` and
`hole_clearance` violations. New-copper findings always appear in `violations`
and make `success` false. Findings that involve only fixed input copper are
governed by `via_dfm_fixed_copper`: the default `warn` puts them in
`fixed_input_violations` without blocking success, `error` keeps them in
`violations`, and `ignore` omits them; a `fixed_input_via_dfm` diagnostic
always reports the policy and count. A mixed pair (fixed and newly routed
copper) is a blocking `violations` entry. When drill data is missing,
diagnostics report `via_drill_unknown` and `effective_options.via_dfm_checked`
is false instead of silently claiming the hole checks passed;
`effective_options` also reports resolved/total drill coverage.

`checkpoint_on_best` / `checkpoint_interval_ms` persist the live global-best
snapshot while routing. Snapshots are offered from inside a negotiation round
as soon as a pass improves the retained global-best routed count; only strict
global-best gains are checkpointed (never a regressed pass). A nonzero
`checkpoint_interval_ms` is a minimum interval across passes, including for
`checkpoint_on_best`; zero lets every best gain write. Each write uses an
atomic replace for the SES file, the optional checkpoint DRC
(`checkpoint_drc`), and a `<output>.status.json` sidecar containing `job_id`,
`status`, `round`, `pass`, `routed`, `connections`, `elapsed_ms`,
`updated_at`, `stop_reason` and `drc_violations`; `checkpoint_output`/
`checkpoint_drc_output` default to `output`/`drc_output`. Final or
graceful-stop output atomically replaces the last checkpoint and records the
final result round/pass in the sidecar. `GET /jobs/<id>` reports
`stop_requested`, `stop_reason`, `checkpoint` and `last_checkpoint_ms`.

Portfolio racing is on by default in auto mode. The baseline always runs first;
when auto accepts the board, each selected variant runs a full route (including
same-grid retry, refinement, neckdown and optimizer) with a probe control that
shares the deadline, cancellation and stop flags but suppresses progress, round
and snapshot callbacks. Total wall time is the sum of the variants actually
run, so always mode (`portfolio_auto=false`) about doubles routing work on
every board, while auto adds G-Cell work only on structurally hard boards.
Preflight memory still reserves one retained result per selected variant
because skips are decided after the baseline finishes; lower
`portfolio_max_variants` or disable racing when the budget is tight. The
`gcell` variant enables the opt-in G-Cell corridor planner; see
[Router architecture](router.md#portfolio-racing-auto-by-default) for the
auto gates, selection rule and limitations. Only the champion replays its round
summaries and offers a single final snapshot, so checkpointing writes only the
champion and long runs receive no live-best checkpoint until the race ends. A
`partial` status with a completed champion means a later variant was
interrupted; the champion copper is still the best completed result. A race that
reaches `max_variants` with every selected variant completed is a normal
completed run.
Selection does not run DRC; DRC remains a post-route check.

`route` exposes placement micro-adjustment through
`placement_enabled`, `placement_fixed_components`,
`placement_movable_components`, `placement_max_movable_pins`,
`placement_radius_um`, `placement_step_um`, `placement_rotations`,
`placement_max_candidates`, `placement_max_rounds`, `placement_evaluation`
and `placement_time_budget_ms`, plus the optional outputs
`placement_report_output`, `adjusted_dsn_output` and `adjusted_pcb_output`.
The rules and macro-preservation guarantees are the same as the CLI; placement
outputs require a file-based `design` and `placement_enabled=true`, and
checkpointing cannot be combined with placement search. When enabled, the
result includes a `placement` object with the same report fields as
`--placement_report`, `wrote` reports the placement output paths, and
diagnostics include `placement_summary` plus any skip/fallback notes. `inspect`
returns `component_refs` and `locked_components` to help choose fixed or
movable lists; placement search diagnostics also include
`placement_large_components_fixed`, `placement_skipped_components`,
`placement_search_stopped` and `placement_search_time_budget` when relevant.

`routing.rounds` reports one object per negotiation round with `round`,
`passes`, `end_routed`, `best_routed`, `stopped_by` and `elapsed_ms`.
The retained `best_routed` count is updated before a pass-interrupting time
budget or stop returns, so it is never below `end_routed`. If `keep_best_pass`
retains an earlier pass, the round's `end_routed` still describes the final
pass and `best_routed` describes the retained best.
`stopped_by` is one of `completed`, `max_passes`, `max_ripups`,
`no_progress`, `no_ripup`, `no_improvement`, `cycle`, `time_budget`,
`cancelled` or `stopped`. A pass ceiling of 0 removes the ceiling; the run is
then bounded by the other guards, `time_budget_ms`, graceful stop and
cancellation. Set the progress heuristics to 0 to keep only completion, true
cycle, time-budget, graceful-stop and cancellation stops. An unlimited run without a time budget can explore a very
large state space before a true cycle repeats; set `time_budget_ms` as an outer
bound. `keep_best_pass` is opt-in: when enabled, a round returns
the best pass state even if a later rip-up regressed, and the optimizer runs
on that retained state.

`effective_options` reports `grid_pitch_reason` (`explicit`, `adaptive`,
`coarsened`, `fallback` or `refinement`), the effective `gpu_policy` with
`gpu_min_builds` and the auto window fields (`gpu_enabled` in
`effective_options` is false when `gpu_enabled=false` or `gpu_policy=off`),
`gpu_used`/`gpu_attempted` (`gpu_used` means at least one map build ran on the
GPU, including intermediate repair/round rebuilds, while `routing.gpu_maps`
counts the maps retained in the reported result), the
selected GPU `gpu_selected_adapter`, `gpu_selected_backend`,
`gpu_device_type` and `gpu_driver`, `gpu_fallback_reason` for a failed GPU
attempt, and `gpu_policy_skips`/`gpu_policy_reason` when the auto policy keeps
map builds on the CPU. `requested_options` echoes `gpu_search_enabled`,
`gpu_search_policy`, `gpu_search_min_nodes` and `gpu_search_mode`;
`effective_options` echoes the resolved `gpu_search_policy` and
`gpu_search_enabled` (true only when GPU search was actually enabled for the
run), and `routing.gpu_search` reports `enabled`, `policy`, `searches`,
`fields`, `pruned`, `routes`, `uploads`, `fallbacks`, `ms` and per-reason
`reasons` counts (see [GPU hybrid search](router.md#gpu-hybrid-search)).
Boards skipped by `auto` report `auto_skipped` in `reasons` and do not
increment `fallbacks`. `routing.nodes` and `search_steps` count CPU pops only.
It also echoes the resolved `angle_restriction`, `via_in_pad`,
`via_touching_pad`, `via_dfm_fixed_copper`, fixed-copper map, hole clearances
and drill mapping, and adds `fixed_non_octilinear_copper`,
`via_drills_resolved`, `via_drills_total` and `via_dfm_checked`.
`memory_estimate_bytes` gives the preflight estimate breakdown, including a
`gpu_search` component for device buffers held by GPU hybrid search and the
per-worker prune field in prune mode (0 when disabled or when the `auto` gate
excludes the board). Its `portfolio` field
reserves 8 MiB per extra selected variant for retained champion copper (the
sequential race keeps one map set and search buffer pool live, so `maps`,
`history`, `worker_search` and `gpu_search` are not multiplied), and
`portfolio_variants` reports the selected count. Admission still rejects a job
whose estimate exceeds its effective `memory_budget_mb`; lower
`portfolio_max_variants` or raise the budget to admit it. Diagnostics

include bounded `optimizer_summary`, `fanout_summary`, `bga_escape_summary`, `diff_pair_summary` and `teardrop_summary`
entries with candidate, improved and skipped counts, plus
`grid_refinement_summary`, `grid_pitch_selected` and `sequential_retry` when
those automatic paths run. Partial snapshots also report
`optimizer_skipped_partial`, `octilinear_cleanup` (or
`octilinear_skipped_cancelled` / `octilinear_skipped_disabled`) and checkpoint
diagnostics
(`checkpoint_summary` or `checkpoint_failed`). Angle and DFM diagnostics add
`fixed_non_octilinear_copper`, `angle_restriction_unrouted`,
`via_drill_unknown`, `via_drill_mapping_unused` and `fixed_input_via_dfm`;
fixed-copper map diagnostics add `fixed_copper_map_applied`,
`fixed_copper_map_unknown_key`, `fixed_copper_map_net_unknown`,
`fixed_copper_map_unconverted` and `fixed_copper_map_multiple_matches`; an
automatic pad-escape retry adds `escape_width_neckdown`. `GET /health` reports
`gpu_compiled`, the last GPU adapter/backend/device/driver and failure,
`retained_jobs`/`max_retained_jobs`, logging settings, the config-size limits
and the `graceful_stop`/`checkpoints` capabilities.

`inspect` returns the board summary plus sorted `component_refs`,
`locked_components` (DSN `(lock_type position)` or KiCad `(locked yes)`),
`fixed_copper` conversion counts, input `diagnostics` and `layout` (the
read-only `rurouting-profile/1` BoardProfile, including `layout_score` at the
default 900000 ms budget). `layout` includes `pin_escape`: the same obstacle
maps and passable-pin filter as routing report `connections`,
`reachable_connections`, `unreachable_connections`, source/target/both
counts, `unreachable_pins`, sorted `unreachable_pin_refs`, per-class and
top-component counts and a few examples; an unreachable connection has no
passable pin cell for its source
or pin target at the planned class width/clearance and grid. A
`pin_escape_unreachable` warning issue reports the counts and affected
components and that more negotiation time at that grid cannot start those
connections; finer-grid refinement or pad-escape neckdown may still recover
some of them. When `pad_escape_width_um` is configured,
`pin_escape.pad_escape` reports a preflight at that width: `width_um`,
connections, reachable and unreachable counts, `unreachable_pins`,
`recoverable_connections` (nominal unreachable connections that become
startable) and `by_class`; otherwise it is `null`. A route result's
`pin_escape` reflects the grid and effective width of the returned route, so
it can be lower after the neckdown retry. `drc` returns
`violations`, `fixed_input_violations`, `ignored_class_violations`,
`new_copper_violations`, `fixed_input_clearance_violations`,
`same_footprint_violations` and `placement_fixable_violations`; each
blocking violation carries `fixed_input`, pad `component`/`pin` references and
`same_footprint`/`placement_fixable` flags when it is a pad-pair finding,
plus `class`/`class2` net-class names for the two items,
the same `diagnostics` shape as `inspect`/`route`, `fixed_copper` and a compact
`effective_options` object (`copper_to_edge_um`, `via_in_pad`,
`via_touching_pad`, `hole_to_hole_clearance_um`, `hole_clearance_um`,
`via_dfm_fixed_copper`, `fixed_copper_nets`, `via_drills_um`,
`default_via_drill_um`, `ignore_net_classes`, `routing_intent`,
`pad_escape_width_um`,
`via_drills_resolved`,
`via_drills_total` and
`via_dfm_checked`). If `output` is supplied, the tool writes exactly the JSON
it returns. `drc` accepts `fixed_copper_nets` or `fixed_copper_map` and
`via_dfm_fixed_copper` so DRC-only callers see the same input diagnostics,
fixed-copper conversion and drill coverage as `inspect` and `route`.

The hard-gate and profile issue messages account for every fixed-input finding:
the intra-footprint share (with the two-pin-component subset), cross-footprint
placement-fixable findings, and any remaining "other" findings such as
board-edge clearance that placement cannot address.

`inspect` and `drc` accept `ignore_net_classes` as well. Fixed-input DRC
findings that involve an ignored net class move to `ignored_class_violations`
and stop blocking; new-copper findings against ignored copper remain in
`violations`. `inspect.layout` uses the same ignored classes for its residual
connections and hard gate. `drc_summary.ignored_class_violations` reports the
count when `review` computes or receives it.

`route`, `drc`, `inspect`, `layout_profile`, `review` and job configs accept
the inline `routing_intent` object (same schema as `routing-intent.json`).
`inspect.layout.connectivity` adds `pour_deferred_nets`,
`fixed_obstacle_nets`, `do_not_route_nets` and the full `routing_intent`
object; those nets are absent from residual connections, `routing.unrouted`
and failed results, but their fixed-input geometry stays in real DRC even when
their class is also listed in `ignore_net_classes`.

Route results include `pin_escape` (or `null` when routing stopped before maps)
and `routing.reachable_connections` / `routing.unreachable_connections`. A route
result's `pin_escape` is computed on the grid of the returned route: finer-grid
refinement or the pad-escape neckdown can resolve a preflight finding, and
connections that remain are ones the returned configuration could not start.
`pin_escape_unreachable` is emitted only when the returned route still has
unreachable connections; its message says whether the fallback stages may
still recover them (partial, stopped or cancelled) or already ran (completed).
`reason_codes` separate `route_unreachable_connections`,
`route_fixed_input_drc` and `route_new_copper_drc` (and keep
`route_fixed_input_violations` for fixed-input via DFM findings); a route that
introduces no new copper violations is reported as such even when fixed-input
DRC remains.

`inspect`, `layout_profile`, `review` and `drc` accept the via DFM and drill
mapping options (`via_in_pad`, `via_touching_pad`, `hole_to_hole_clearance_um`,
`hole_clearance_um`, `via_drills_um`, `default_via_drill_um`,
`via_dfm_fixed_copper`); the profile-producing tools apply them to the
fixed-input DRC/DFM gate. Supplying `via_drills_um` or `default_via_drill_um`
can therefore clear a `hard_gate_dfm_coverage` warning on a DSN without a
`.kicad_pro` supplement.

`inspect`, `layout_profile` and `review` also accept `pad_escape_width_um` for
the `pin_escape.pad_escape` preflight; when the review recommends a route,
`review.route_plan.recommended_options` preserves it when supplied. `route`
accepts it for the actual neckdown retry
and echoes it in requested/effective options.

The five routing/review MCP tools carry the shared `rurouting-agent/1` fields
(`schema_version`, `tool`, `reason_codes`, `input` and `manifest`); existing
route/DRC fields are unchanged. The job tools return the shared job snapshot
(`job_id`, `tool`, `status`, `progress`, `elapsed_ms`, `checkpoint`, stop
flags/reason, `result`/`error` and relative HTTP URL fields); a completed job's
`result` is the route tool result with its envelope and manifest. Job state is
server-process state shared with `/jobs`; the MCP transport remains stateless.
Every BoardProfile includes `layout_score`;
`layout_profile` and `review` accept `time_budget_ms`, and the hosted server
exposes the same layout feedback through `POST /layout-feedback`. `route`,
`drc`, `layout_profile` and `review` accept `manifest_output` and report the
written path in `wrote.manifest`; `review` also accepts `profile_output`. The
field tables, BoardProfile/layout-score sections, review decisions and
manifest/artifact semantics are in [Agent routing](agent.md).

Over stdio, `tools/call` accepts `_meta.progressToken` and emits standard
`notifications/progress` for grid, routing passes, refinement, optimizer, DRC
and output. Routing emits pass-start and accepted-connection events, and job
status refreshes `progress.elapsed_ms` between events; events include
phase/round/pass/routed/best_routed/elapsed data. A client can send
`notifications/cancelled` with the
matching `requestId`; the worker stops at the next safe boundary. Route calls
run in a worker thread so progress and cancellation are processed while
routing.

The HTTP `/mcp` endpoint stays stateless synchronous JSON-RPC and has no
server-to-client notification stream. For long routes, MCP clients should use
`job_submit`, poll `job_status`, and control execution with `job_stop` or
`job_cancel`; `job_artifacts`/`job_artifact` retrieve route artifacts. The
`/jobs` and artifact HTTP endpoints below remain for non-MCP HTTP clients and
share the same server-side job registry and limits. `POST /layout-feedback` is a separate
synchronous endpoint: it takes the `layout_profile` inputs (`design`/
`design_text`, optional `name`, `fixed_copper_nets`/`fixed_copper_map`,
`ignore_net_classes` and `time_budget_ms`, and no output paths), returns the
`layout_profile` result with `layout_score`, and is not a `/jobs` job; it never
consumes route job admission, workers or queue capacity. It is authenticated
like `/jobs` when `RURUTING_MCP_TOKEN` is set. See
[Agent routing](agent.md#hosted-layout-feedback).

- `POST /jobs` accepts route jobs only: legacy route arguments, or an envelope
  `{"tool": "route", "arguments": {...}, "artifacts": true|false}`. Any other
  `tool` value is rejected with `400 Bad Request` and a message pointing to
  `/layout-feedback`. It returns `202 Accepted` with `job_id`, `tool`,
  `status`, `status_url`, `stop_url` and `cancel_url`, plus `artifacts_url`
  when artifact storage is configured.
- `GET /jobs/<id>` returns `tool`, `status` (`queued`, `running`, `completed`,
  `partial`, `cancelled` or `failed`), `stop_requested`, `stop_reason`, the
  latest `progress` (preserving last known round/pass/routed/best_routed/
  connections across phase-only DRC/output events and populated from the
  final result at completion), elapsed time, the latest `checkpoint` metadata
  and `last_checkpoint_ms`, the route result (`result`, including its
  `manifest`) or `error`, and `artifacts_url` when configured.
- `POST /jobs/<id>/stop` requests a graceful stop: queued jobs leave the queue
  without running, running jobs stop at the next safe boundary, retain the
  best snapshot, run DRC, write configured outputs and finish with `status:
  "partial"` and `stop_reason: "user_stop"`. Repeating it on a terminal job is
  a no-op.
- `POST /jobs/<id>/cancel` requests cooperative hard cancellation; queued jobs
  leave the queue at admission and running jobs stop at the next safe
  boundary without DRC or output writes. Cancel takes priority over stop.
- `GET /jobs/<id>/artifacts` returns the job manifest plus artifact names,
  sizes, digests and download URLs; `GET /jobs/<id>/artifacts/<name>` returns
  one artifact. Route artifact jobs (`artifacts: true`) require `artifact_dir`,
  accept inline `design_text` only, reject server filesystem path fields and
  write `route.ses`, `route.drc.json` and `manifest.json` under
  `<artifact_dir>/<job_id>/`. There are no `layout_profile` or `review` job
  artifacts; call those tools synchronously via `/mcp` or stdio. The envelope,
  artifact layout and isolation rules are in
  [Agent routing](agent.md#hosted-route-jobs-and-artifacts).

Async jobs share the same server limits and authentication rules as MCP.
`GET /health` returns JSON with the version, `gpu_compiled`, capabilities
(including `artifacts`, `layout_feedback`, `layout_feedback_endpoint` and
`agent_schema`), configured limits and active/queued/reserved job state. The
agent card adds compiled capabilities, the `layoutFeedback` endpoint and
configured limits.

Supported methods are `initialize`, `ping`, `tools/list` and `tools/call`.
Notifications are accepted without a response, client responses are ignored,
and JSON-RPC batches are rejected as required by protocol revision 2025-06-18.
`initialize` validates `protocolVersion`, `capabilities` and `clientInfo`,
returns `2025-06-18` (falling back to that version when another is requested)
and advertises only the `tools` capability.

The HTTP transport is stateless. It issues no `Mcp-Session-Id`, offers no SSE
stream, and returns `405 Method Not Allowed` for `GET` or `DELETE` on the MCP
endpoint. POST requests must use `Content-Type: application/json`; `Accept`
must allow JSON when present. `MCP-Protocol-Version` is validated against
`2025-06-18` when supplied. Errors use standard HTTP status codes, with
JSON-RPC error bodies for parse errors and invalid requests. Accepted
notifications and client responses return `202 Accepted` with no body.

Requests are limited by the configured header, body, connection and socket
timeout values (defaults: 64 KiB headers, 32 MiB body, 32 concurrent
connections and 30 s socket timeouts). `Origin` headers are restricted to
loopback hosts. CORS echoes only the validated origin and never sends `*`.
Setting `RURUTING_MCP_TOKEN` requires `Authorization: Bearer <token>` on MCP,
`/jobs` and `POST /layout-feedback` endpoint requests (including stop, cancel
and artifact downloads); preflight `OPTIONS` remains unauthenticated, and
binding a non-loopback address without a token logs a warning. `/health` and
the agent card remain public metadata.

All eleven tools declare JSON Schema 2020-12 `inputSchema`/`outputSchema`
contracts, titles, descriptions and behavior annotations. Input schemas forbid
unknown properties, require exactly one input form (`route` accepts `design`,
`design_text` or `job_config`; `drc`/`inspect`/`layout_profile`/`review` accept
`design` or `design_text`; `job_submit` accepts route arguments plus
`artifacts`; `job_artifact` requires `job_id` and `name`; the other job tools
require `job_id`), and encode type and range constraints. Successful `tools/call`
results include a pretty JSON text block and a `structuredContent` object that
matches the output schema. Invalid arguments return protocol error `-32602`;
design parsing, I/O, queue rejection and routing failures return `isError: true`
tool results.

- `route`: load a DSN/KiCad file or inline `design_text`, route with optional
  overrides or a `job_config` file, write `output`/`drc_output` if given, and
  return `status`, `success`, board/routing statistics (including `gpu_maps`,
  `grid_refinements`, `grid_refinement_attempts`,
  `grid_refinement_skipped`, `sequential_retry_attempts`, `grid_pitch_reason`,
  optimizer cost/candidate and fanout/teardrop counts, `negotiation_stopped`,
  `present_congestion`, `present_congestion_gated`,
  `present_congestion_history_cells` and
  `style_traces`), `stop_reason`, unrouted
  connections, the DRC report,
  written paths, `requested_options`, `effective_options` (final adaptive
  grid pitch, worker count, applied flags, checkpoint paths and fallback
  diagnostics), optional `placement` search report, `diagnostics`, and the
  common `rurouting-agent/1` fields plus `manifest`. `manifest_output` writes
  the manifest.
- `drc`: run clearance checking on an existing design, optionally write the
  report to `output`, and return the JSON report with the common
  `rurouting-agent/1` fields and `manifest`; `manifest_output` writes the
  manifest.
- `inspect`: parse a design and return layers, nets, classes, planes and
  counts. New explicit counts are `placements`, `footprint_images`,
  `physical_pads`, `pad_layer_shapes`, `via_definitions` and `placed_vias`;
  legacy `components`, `pads` and `vias` remain for compatibility.
  `component_refs` and `locked_components` help choose placement fixed/movable
  lists. `layout` returns the read-only `rurouting-profile/1` BoardProfile,
  including `layout_score` at the default 900000 ms budget. `diagnostics`
  reports non-fatal input deviations such as normalized duplicate outlines.
  The common `rurouting-agent/1` fields and `manifest` are included; `inspect`
  writes no output files and has no `manifest_output`.
- `layout_profile`: read-only static review returning the BoardProfile (hard
  gate, residual router connections, airwire, density, escape, approximate
  crossings and router-aligned `layout_score`) with the common envelope.
  `time_budget_ms` (default 900000) selects the layout-score horizon; optional
  `output` writes the full tool result and `manifest_output` writes the
  manifest. It never routes, recommends internal placement or reworks the
  layout; `layout_score.optimization` only advises whether external layout
  improvement is worth considering before routing. Use `review` for a routing
  decision.
- `review`: read-only DSN routing review returning a decision (`route_now`,
  `route_with_tuning`, `inspect_input` or `fix_layout`), summary, BoardProfile
  (including `layout_score` at the requested `time_budget_ms`), `route_plan`
  (recommended route options, budget, stages, rationale, avoid), localized
  issues, `next_actions` and optional `drc_summary`/`route_summary`. Optional
  `output`, `profile_output` and `manifest_output` write the full result, plain
  profile and manifest. It never recommends internal placement search,
  schematics or text-to-PCB. The envelope, layout score, decision rules, 0496
  guidance and example output are in [Agent routing](agent.md).
- `job_submit`: submit an asynchronous route job with the same arguments as
  `route` plus optional `artifacts` (default false). Returns the shared job
  snapshot with `job_id`; poll `job_status`. With `artifacts=true`, requires
  server `artifact_dir` and inline `design_text`, and rejects server path and
  output fields (the same isolation rule as `/jobs` artifact jobs). MCP
  wrapper for `POST /jobs`.
- `job_status`: return the shared job snapshot for a `job_id` (status,
  progress, elapsed/checkpoint metadata, result/error, stop flags). MCP
  wrapper for `GET /jobs/<id>`.
- `job_stop` / `job_cancel`: request graceful stop (partial result, DRC and
  configured outputs) or cooperative hard cancellation (cancelled, no
  outputs); both return the updated snapshot. MCP wrappers for
  `/jobs/<id>/stop` and `/jobs/<id>/cancel`.
- `job_artifacts`: list an artifact job's manifest and artifact metadata
  (`kind`, `name`, `bytes`, `digest`, relative `url`); `job_artifact` returns
  one UTF-8 text artifact (`route.ses`, `route.drc.json`, `manifest.json`)
  with content and digest. Non-UTF-8 artifacts return an error; use the hosted
  HTTP download endpoint for binary artifacts.

The MCP layer follows the MCP 2025-06-18
[lifecycle](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle),
[transport](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)
and [tools](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)
specifications, plus the schema and structured-result conventions of the
official Rust SDK (`rmcp`) and MCP security guidance.

## Current scope

The router reads the input formats above, builds a clearance-aware grid and
routes with deterministic A*, negotiated rip-up, configurable finer-grid
refinement (two levels by default), an optional optimizer, a default
45-degree angle rule, via DFM constraints and optional octilinear cleanup. It
routes only automatic targets: `routing-intent.json` can declare pour-deferred
nets and fixed physical obstacles that stay in the obstacle map and real DRC
without being routed or reported as unrouted. It
can optionally refine the existing placement with bounded router-guided moves
(disabled by default; not a global placer). It writes SES and DRC JSON,
verifies the emitted SES against the design by default (`--verify_ses auto` and
`--ses` CLI modes, MCP `route`/`drc` verification options), and exposes the same
engine through
the CLI and MCP server. The MCP server also
exposes the read-only DSN-routing agent workflow (`inspect.layout`,
`layout_profile`, `review`) with the shared `rurouting-agent/1` envelope,
router-aligned `layout_score`, the separate synchronous hosted
`POST /layout-feedback` endpoint, route-only hosted jobs/artifacts and the
MCP job tools (`job_submit`, `job_status`, `job_stop`, `job_cancel`,
`job_artifacts`, `job_artifact`); see
[Agent routing](agent.md). The CLI also exposes a read-only
`rurouting profile -de <design>` summary of the BoardProfile and layout score
without routing. GPU rasterization uses the auto map policy by default in the
default build and covers obstacle maps only; an opt-in GPU hybrid search can
take over long A* searches, and CPU is the fallback.

Geometry-based BGA escape/fanout is available for detected BGA-like pad arrays
(`--router.bga_escape auto`, opt-in because fixture evidence shows mixed
results; default `off`): pad arrays are detected from pad
geometry only, escaped outer-ring-first with radial-outward stub+via
placements checked through the exact via, clearance and DFM maps, and reported
in `routing.bga_escape`. It is a local per-pad escape/fanout stage, not a
joint plane/layer escape router across the whole array, and it does not infer
BGA-like parts from component or image names. Explicit differential-pair
metadata (`rurouting-diff-pairs/1`) enables pair trace width, leader-first
ordering, a soft follower coupling guide, exact post-route gap/coupling
reporting and a shorter-net meander equalization pass; coupled dual-net
negotiation and widening a pair beyond its net-class clearance or width are not
supported. Both stages are no-ops without BGA geometry or pair metadata.

Not implemented: a native GUI, a general-purpose REST API, schematic
generation, text-to-PCB or netlist synthesis, geometric push-and-shove, global
automatic placement, side flips or component swaps, routing from an initial
`.ses` session, full `KiCad` thermal, antipad and zone topology, plane window
cutouts (treated as solid planes), full joint BGA escape/layer planning, and
coupled dual-net differential-pair negotiation. An `.ses` file is accepted
only as verification input. The agent product is DSN routing only. The detailed
algorithmic limits are in [Router limitations](router.md#limitations).
