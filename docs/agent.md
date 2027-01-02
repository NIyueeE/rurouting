# Agent routing guide

> English | [简体中文](agent.zh.md)

This page defines the DSN-routing agent product: the shared response contract,
the read-only BoardProfile with its router-aligned `layout_score`, review
decisions, the layout-feedback and routing workflow, hosted route jobs and
artifacts, and their MCP job lifecycle wrappers. Installation, input formats, CLI options and MCP transport details
are in [Usage](usage.md); measured router results are in
[Benchmarks and performance](benchmarks.md).

## Scope

rurouting is a headless Specctra DSN and KiCad JSON autorouter. The agent
product covers routing an existing board design only:

- read-only preflight and static risk profiling, including a router-aligned
  completion-probability estimate (`layout_score`);
- a routing decision with recommended route options, budget and next actions;
- routing, DRC and deterministic result metadata;
- explicit output paths or hosted route artifacts for the caller to collect.

The agent layer adds no schematic generation, text-to-PCB conversion, netlist
synthesis or global placement. Placement micro-adjustment remains an opt-in
engine R&D option for an existing placement (disabled by default). It is not
part of the review decisions, next actions or agent workflow, and `review`
never recommends placement search, schematics or text-to-PCB. If `layout_score`
suggests that the input layout limits completion, improving the layout
externally is the caller's decision; the agent workflow routes the supplied
layout and does not move parts.

The routing engine and its default policy are unchanged: `layout_profile` and
`POST /layout-feedback` provide static profiling and layout-score triage, and
`review` recommends existing route options. They do not tune defaults or alter
route output geometry.

The contract is available through the local stdio MCP server and the hosted
HTTP MCP server with tool parity. The hosted server also exposes a separate
synchronous `POST /layout-feedback` endpoint for layout feedback and
route-only async `/jobs` with route artifacts. Both MCP transports expose the
five routing/review tools plus six job tools (`job_submit`, `job_status`,
`job_stop`, `job_cancel`, `job_artifacts`, `job_artifact`) that wrap the
`/jobs` lifecycle and artifact endpoints. The CLI keeps its route/DRC
interface and adds the read-only `rurouting profile` summary.

## Agent workflow

The standard flow is `inspect -> layout feedback -> external layout decision ->
review -> route/job_submit -> drc/status -> review/artifacts`. Use the same
design input for every step; compare `input.content_digest` when a caller may
have changed the files.

1. **Inspect.** Call `inspect` to confirm the design parses and to read
   layers, net classes, keepouts, existing copper, `component_refs`,
   `locked_components`, `fixed_copper` counts and input `diagnostics`.
   `inspect.layout` already carries the BoardProfile including `layout_score`
   at the default 900000 ms budget, so inspect may be enough when no other
   budget or output file is needed. Use the returned class names for
   `ignore_net_classes` (and `priority_net_classes` on `route`). Passing
   `ignore_net_classes` to `inspect` scopes its residual connections, hard gate
   and layout score to the routed classes. `routing-intent.json` (or the
   inline `routing_intent` object) declares `pourNets` and
   `fixedObstacleNets`: those nets are excluded from residual connections,
   `routing.unrouted` and automatic routing targets, but their pads stay in the
   obstacle map and real DRC. `inspect.layout.connectivity` reports
   `pour_deferred_nets`, `fixed_obstacle_nets`, `do_not_route_nets` and the
   full `routing_intent` object.
2. **Layout feedback.** Call `layout_profile` (local stdio or hosted `/mcp`) or
   the hosted synchronous `POST /layout-feedback` endpoint. Pass the design and
   an optional `time_budget_ms` (default 900000) and read
   `profile.layout_score`: `probability`/`percent`, `band`, `optimization`,
   the pressure `factors`, `router_policy` and the `estimated` work. `band:
   blocked` means the hard gate failed; `band: unlikely` means the current
   layout and policy are estimated to leave connections unrouted within the
   budget.
3. **Decide on external layout rework.** `layout_score` is advisory triage:
   - `blocked` (hard gate failure): do not route. Fix the input or layout and
     re-run layout feedback. `review` also refuses to route and returns
     `fix_layout` for layout/physical hard-gate failures (or `inspect_input`
     for input/netlist integrity failures).
     A routing-intent pour or fixed-obstacle net intentionally keeps its
     fixed-input geometry in real DRC, so those findings still block the hard
     gate even when the class is also listed in `ignore_net_classes`; the
     `fix_layout` decision is therefore expected until the caller changes the
     rules/footprint or accepts the fixed-input findings. The routing-intent
     connection exclusion itself still takes effect.
   - `unlikely` with `optimization.priority: recommended`, or `possible` with
     `consider`: decide with the caller whether improving the input layout
     externally is worthwhile. The agent workflow does not move parts, rework
     layouts or route from a layout it was not given. If the caller can improve
     the
     layout externally, do that and re-run layout feedback before routing;
     otherwise continue with `review` and `route` and expect the result the
     route actually reports.
   - `likely` with `none`: no layout rework is indicated; continue.
   Treat the score as an advisory static estimate, not ground truth. `route`
   and `drc` results are the ground truth.
4. **Review.** Call `review` to get the decision, summary, localized issues,
   recommended route options, budget, stages and `next_actions`. Pass
   `route_plan.recommended_options` to `route` unchanged and reuse the same
   design input; substituting options can change the outcome the review
   described. High static risk can keep `route_with_tuning` even when
   `layout_score` recommends external layout improvement (`0496` is the
   reference case); the decision to rework the layout externally remains the
   caller's and is not one of the review's placement actions.
5. **Route.** Call `route` with the reviewed options and explicit output
   paths (or a `job_config` file). A route succeeds only when `status` is
   `completed`, `routing.unrouted` is empty and `drc.violations` is empty.
   Fixed-input via DFM findings stay in `drc.fixed_input_violations` under the
   default `via_dfm_fixed_copper: "warn"` policy and do not block success.
   Fixed-input DRC findings that involve an ignored net class stay visible in
   `drc.ignored_class_violations` and do not block; new-copper findings against
   ignored copper remain in `drc.violations`. Nets declared by routing intent
   (`pourNets`, `fixedObstacleNets`, and always
   `__ROUTING_NO_NET_OBSTACLES__`) are the exception: their fixed-input
   findings stay in real blocking `drc.violations` even when their class is
   ignored. They are not in `routing.unrouted` and are not failed
   connections.
   The route result also reports `pin_escape`: connections whose source or
   target pin has no passable grid cell on the grid that produced the returned
   route. At that grid more negotiation time cannot start them; if they remain
   after the configured refinement and pad-escape neckdown, fix the layout,
   footprint or class rules instead. A preflight profile may list them at the
   planned grid before routing; the route result reports what remains.
   Ordinary fine-pitch or pad-escape limits belong to the router's controlled
   pad-escape rule: `route`/`review` accept `pad_escape_width_um` for an
   absolute local neckdown width, and profiles report a
   `pin_escape.pad_escape` preview at that width. Do not send same-footprint
   pad overlap, same-component class-floor or ordinary fine-pitch escape
   findings to an external placement optimizer; only `placement_fixable`
   cross-component pad pairs are placement candidates. Keep
   unreachable connections distinct from routable
   connections the router merely left unrouted, and check
   `drc.new_copper_violations` separately from
   `drc.fixed_input_clearance_violations`: a route that introduces no new
   copper violations still leaves fixed-input SMT-pad DRC for the layout
   owner.
   Report partial, stopped, cancelled, unrouted and DRC outcomes explicitly.
   For long-running work, submit the same arguments through `job_submit`
   (adding `artifacts: true` for an artifact job), poll `job_status`, and use
   `job_stop` or `job_cancel` when the run must end early. Avoid overlapping
   route or job calls for the same board.
6. **Confirm.** Call `drc` when a standalone clearance check is needed. `drc`
   inspects the input board and never routes.
7. **Summarize and deliver.** Call `review` again with `route_result` and/or
   `drc_result` to obtain `route_summary`/`drc_summary`, then return the SES,
   DRC, profile and review files from their explicit paths. For an artifact
   job, use `job_status` for the result and `job_artifacts`/`job_artifact` for
   the files; the HTTP artifact endpoints carry the same files for non-MCP
   clients. Read `wrote` and `manifest.artifacts` to see what was actually
   written.
   If `route_summary.assessment` is `clean`, report the clean outcome and do
   not reroute solely because high static risk keeps
   `decision: "route_with_tuning"`; M0 keeps static-risk precedence and
   exposes the outcome in `route_summary`; the limitation is recorded in issue
   #62 and no reroute-suppression change is currently planned.

Do not start overlapping route calls for the same board. For long runs,
prefer MCP `job_submit`/`job_status`/`job_stop`/`job_cancel` with a time budget
so progress, graceful stop and route artifacts are available; non-MCP HTTP
clients can use route-only `/jobs` with the same server-side registry.
`POST /layout-feedback` is synchronous and separate from jobs; it never queues
a job and never waits for route admission. If a route ends as `partial`
because its budget expired, either raise the budget as `review` recommends or
report the partial result; do not silently treat it as completed.

## Contract

### Schema identifiers

| Identifier | Version | Scope |
|------------|---------|-------|
| `rurouting-agent/1` | agent envelope | every routing/review MCP tool result, `/layout-feedback` response and hosted job result |
| `rurouting-profile/1` | board profile | `layout_profile.profile`, `inspect.layout`, `review.profile` |
| `rurouting-layout-score/1` | layout score | `layout_score` nested in every BoardProfile |
| `rurouting-manifest/1` | run manifest | `manifest` in every routing/review tool result and `manifest_output` file |
| `rurouting-ses-verification/1` | SES verification report | `route.ses_verification` when verification runs (default `verify_ses=auto`), `drc.ses_verification` when `ses`/`ses_text` is supplied, and `ses_verification_output` / CLI `--ses_report` files |

The agent layer does not change default routing policy or route output
geometry.

### Common response fields

Every routing/review MCP tool result includes the shared top-level fields below;
`wrote` is added by the tools that write files:

| Field | Meaning |
|-------|---------|
| `schema_version` | always `rurouting-agent/1` |
| `tool` | `route`, `drc`, `inspect`, `layout_profile` or `review` |
| `reason_codes` | deterministic ordered codes for the tool outcome and detected risks or issues |
| `input` | input identity object (see below) |
| `manifest` | `rurouting-manifest/1` object for this call |
| `wrote` | written paths; present on `route`, `drc`, `layout_profile` and `review` |

Tool results then keep their existing fields plus tool-specific additions:
`inspect` adds `layout`; `layout_profile` adds `profile`; `review` adds
`decision`, `summary`, `profile`, `route_plan`, `issues`, `next_actions`,
`drc_summary` and `route_summary`. Every BoardProfile includes `layout_score`.
Existing route and DRC semantics (`status`, `success`, `unrouted`, DRC
findings, `wrote`) are unchanged; only metadata fields are added. `route`
verifies by default (`verify_ses=auto`): it adds `ses_verification` (and
`wrote.ses_verification` when `ses_verification_output` is supplied, otherwise
null), echoes `requested_options.verify_ses`/`effective_options.verify_ses`
(`auto`, `always` or `never`) and `effective_options.verify_ses_ran`, and makes
`success` require verification to pass. `verify_ses: false`/`never` disables
verification and restores the pre-verification result shape; `verify_ses:
true`/`always` forces it even without outputs. `drc` adds `ses_verification`
when `ses` or `ses_text` is supplied and reports
`effective_options.verify_ses: "always"` with `verify_ses_ran: true`.

`POST /layout-feedback` returns the same `layout_profile` result shape
(`rurouting-agent/1` envelope, `tool: "layout_profile"`, `profile` with
`layout_score`, `manifest` and null `wrote` paths).

`reason_codes` is a deterministic, ordered list rather than a closed
enumeration. Current examples:

- route: `route_completed`, `route_partial`, `route_cancelled`,
  `route_failed`, `route_clean`, `route_unrouted_connections`,
  `route_unreachable_connections`, `route_drc_violations`,
  `route_fixed_input_drc`, `route_new_copper_drc`,
  `route_fixed_input_violations`, and, when verification ran (default
  `verify_ses=auto`, or explicitly enabled), `ses_verified` or
  `ses_verification_failed` plus
  `ses_verification_mismatch`/`ses_verification_drc_mismatch`;
- drc: `drc_clean`, `drc_violations`, `drc_fixed_input_violations`,
  `drc_new_copper_violations`, `drc_fixed_input_clearance_violations`,
  `drc_via_dfm_checked`, `drc_via_dfm_unchecked`, plus the same `ses_*` codes
  when `ses`/`ses_text` is supplied;
- inspect: `inspect_ok` or `inspect_input_errors`, `inspect_input_warnings`,
  `inspect_locked_components`, `inspect_fixed_copper_converted`,
  `inspect_fixed_copper_issues`, followed by the nested profile codes;
- layout_profile: `layout_profile_ok` or `layout_profile_blocked`, followed by
  the profile codes such as `profile_ok` and `risk_high_fine_pitch_escape`;
- review: `review_{decision}` plus hard-gate, profile risk,
  `budget_below_recommendation`, DRC and `route_result_{assessment}` codes.

A clean completed route is `["route_completed", "route_clean"]`; a tuning
review for a high-risk profile is
`["review_route_with_tuning", "risk_high_fine_pitch_escape"]`.
`review.route_plan.rationale`/`avoid` and `issues` carry the localized codes
behind the decision.

A route result with its envelope and manifest:

```json
{
  "schema_version": "rurouting-agent/1",
  "tool": "route",
  "reason_codes": ["route_completed", "route_clean"],
  "input": {
    "kind": "file",
    "design": "path/to/a.dsn+path/to/a.rules",
    "supplements": ["path/to/a.rules"],
    "name": "a",
    "content_digest": "fnv1a64:0123456789abcdef",
    "digest_algorithm": "fnv1a64"
  },
  "manifest": {
    "schema_version": "rurouting-manifest/1",
    "run_id": "rr-0123456789abcdef",
    "tool": "route",
    "engine": {
      "name": "rurouting",
      "version": "0.4.0",
      "agent_schema": "rurouting-agent/1",
      "profile_schema": "rurouting-profile/1"
    },
    "input": { "...": "same input object" },
    "options_digest": "fnv1a64:0123456789abcdef",
    "reason_codes": ["route_completed", "route_clean"],
    "artifacts": [
      {
        "kind": "ses",
        "name": "a.ses",
        "path": "path/to/a.ses",
        "bytes": 1234,
        "digest": "fnv1a64:0123456789abcdef"
      }
    ]
  },
  "status": "completed",
  "success": true,
  "...": "existing route fields plus wrote"
}
```

### Job tool responses

`job_submit`, `job_status`, `job_stop` and `job_cancel` return the shared job
snapshot used by the `/jobs` HTTP endpoints: `job_id`, `tool`, `status`
(`queued`, `running`, `completed`, `partial`, `cancelled` or `failed`),
`cancel_requested`, `stop_requested`, `stop_reason`, `progress`, `elapsed_ms`,
`checkpoint`, `last_checkpoint_ms`, `result`, `error`, plus relative
`status_url`, `cancel_url`, `stop_url` and, when artifact storage is configured,
`artifacts_url`. A finished job's `result` is the route tool result, including
its `rurouting-agent/1` envelope and manifest. Job snapshots do not carry a
top-level agent envelope. Job state lives in the server process and is shared
with `/jobs`; `/mcp` remains stateless per request.

`job_artifacts` returns the same listing shape as `GET /jobs/<id>/artifacts`:
`job_id`, `artifacts_url`, `manifest` and `artifacts` entries with `kind`,
`name`, `bytes`, `digest` and relative `url`. `job_artifact` returns one UTF-8
text artifact as `job_id`, `kind`, `name`, `bytes`, `digest`, `content_type`,
`encoding: "utf-8"` and `content`; non-UTF-8 artifacts are rejected and should
be downloaded through the hosted HTTP endpoint.

### Input identity

`input` is identical in the response and in `manifest.input`:

| Field | Meaning |
|-------|---------|
| `kind` | `"file"` for `design` paths, `"inline"` for `design_text` |
| `design` | primary design path plus `+`-joined supplements; `null` for inline input |
| `supplements` | supplemental files in the joined order; `[]` for inline input |
| `name` | resolved or supplied design name |
| `content_digest` | `fnv1a64:<16 hex>` over primary design bytes plus each supplement's bytes in order (a domain separator precedes each supplement), or over inline `design_text` |
| `digest_algorithm` | `"fnv1a64"` |

The digest is deterministic and independent of file paths, so the same bytes
produce the same identity on local and hosted transports.

### Manifest and artifacts

The manifest is deterministic: sorted arrays, no timestamps and no random
values. Field meanings:

| Field | Meaning |
|-------|---------|
| `run_id` | `rr-<16 hex>`; FNV-1a 64 over agent schema, tool, engine version, `content_digest` and `options_digest` |
| `tool` | tool that produced the result |
| `engine` | engine name/version and the agent/profile schema versions |
| `input` | the same input identity object as the response |
| `options_digest` | `fnv1a64:<16 hex>` over canonical JSON of the functional tool arguments, excluding design/name fields and write-only paths |
| `reason_codes` | the same ordered codes as the response |
| `artifacts` | supporting files actually written by this call |

Each artifact record has `kind`, `name` (basename), `path`, `bytes` and a
`fnv1a64:` content digest. The primary result output and the manifest file
itself are named in `wrote` instead of being listed in `manifest.artifacts`,
because a manifest cannot carry the digest of a file it is embedded in.
Supporting files such as SES, DRC JSON, placement reports and a separate plain
`profile.json` are listed. For example, a hosted route artifact job lists
`route.ses` and `route.drc.json` and names `manifest.json` in `wrote`; a
`review` call with `profile_output` lists the plain `profile.json` artifact
while `review.json` is the primary output in `wrote`.

`manifest` is carried in every response. When `manifest_output` is supplied
(accepted by `route`, `drc`, `layout_profile` and `review`), the same object
is written there and the path appears in `wrote.manifest`. Hard cancellation
writes no outputs, so a cancelled route has no manifest file even if
`manifest_output` was requested; its manifest remains in the tool result.
`POST /layout-feedback` accepts no output paths and writes no files; its
`wrote` paths are null.

### SES verification

`rurouting-ses-verification/1` is returned as `ses_verification` for
route-time verification (on by default via `verify_ses=auto`) and for `drc`
with `ses`/`ses_text`, and is written by `ses_verification_output` or CLI
`--ses_report`. Top-level fields are `schema`,
`status` (`passed` or `failed`), `verified`, `drc_clean`, `session`,
`base_design`, `resolution`, `placement`, `copper`, `library`, `drc`,
`counts`, `mismatches` and `diagnostics`. A `mismatches` entry carries
`section` (`header`, `resolution`, `placement`, `copper`, `library` or `drc`),
`code`, `message` and `detail`. `copper` reports fixed and routed wire/via
counts and match flags; `drc` contains the reloaded `ses` report and, for
route-time verification, the `in_memory` report and `agreement`; standalone
`drc` SES verification leaves `in_memory` and `agreement` null. `counts`
summarizes mismatches by section plus copper, placement and DRC counts.
Route-time verification reloads the original design, applies the SES
placement, classifies fixed versus routed copper one-to-one and compares
placement, routed copper and the exact DRC report with the in-memory route.
The full semantics, fixed-copper caveats and the shared exact DRC engine are
described in [Usage](usage.md#independent-ses-verification).

### Board profile

The BoardProfile (`rurouting-profile/1`) is a deterministic, read-only static
view of the board. `layout_profile` returns it as `profile`, `inspect` returns
the same object as `layout`, and `review` nests it as `profile`. Every
BoardProfile includes `layout_score` (see below). When the opt-in placement
search is enabled, its placement report includes `baseline_profile` and each
trial carries a `static_delta` (candidate minus baseline: connections, airwire
HPWL/MST, estimated foreign crossings, peak 10 mm pins, layout-score percent,
risk-tier and escape-risk transitions); placement search is not part of the
agent workflow. The read-only `rurouting profile -de <design>` CLI command
prints a short summary of the same profile and layout score without routing or
writing files.

| Section | Key fields |
|---------|------------|
| `design` | `name`, `layers`, `signal_layers`, `nets`, `components`, `placements`, `physical_pads`, `connections`, `existing_traces`, `existing_vias`, `planes`, `keepouts`, `outline_present`, `board_area_mm2` |
| `hard_gate` | `ok`, `reasons` (`code`, `severity`, `message`), `checked`, `not_checked` |
| `connectivity` | `connections`, `pin_connections`, `plane_connections`, `nets_with_connections`, `dangling_pins`, `nets_with_dangling_pins`, `existing_copper_nets`, `ignored_classes`, `pour_deferred_nets`, `fixed_obstacle_nets`, `do_not_route_nets`, `routing_intent`, `note` |
| `pin_escape` | `grid_pitch_um`, `grid_width`, `grid_height`, `connections`, `reachable_connections`, `unreachable_connections`, `unreachable_sources`, `unreachable_targets`, `unreachable_both`, `unreachable_pins`, `unreachable_pin_refs`, `pad_escape` (or `null`), `by_class`, `top_components`, `examples`, `note` |
| `airwire` | `unit` (mm), `connections_measured`, `connections_without_airwire`, HPWL totals/p50/p95/max, `mst_total_mm`, `by_class`, `longest` |
| `density` | `pin_pads`, pins and connections per 100 mm2, peak pins in a 10 mm window and its center, max pins per component, minimum pin pitch, minimum pad-to-edge distance, `largest_components` |
| `escape` | `risk`, `fine_pitch_components`, `fine_pitch_component_count`, `high_risk_component_count` |
| `crossings` | `estimated_foreign_crossings`, `connections_measured`, `crossings_per_connection`, `method` |
| `risk` | `tier`, `dimensions`, `reason_codes`, `issues`, `note` |
| `layout_score` | `rurouting-layout-score/1` completion-probability estimate; see [Layout score](#layout-score) |

`hard_gate.checked` covers `board_outline`, `net_pin_integrity`,
`pad_layer_integrity`, `fixed_input_drc` and `dfm_coverage`.
`hard_gate.not_checked` explicitly lists `plane_topology`,
`footprint_body_keepout`, `thermal_emi` and `manufacturing_signoff`; items
outside the hard gate are not checked and not implicitly passed.
`risk.tier` is `low`, `moderate` or `high`. Risk dimensions are `hard_gate`
(`ok` or `blocked`) plus `fine_pitch_escape`, `local_density`,
`airwire_crossings` and `board_scale` (`low`, `moderate` or `high`).

Connectivity counts come from the router's actual connection model (existing
copper and planes included), not naive pin-pair counts. The `crossings` value
is a straight-line airwire intersection estimate: a routing-pressure
indicator, not a routability verdict. The profile has no single opaque risk
scalar and no routability probability beyond the separately exposed
`layout_score`. It never claims infeasibility; its `risk.note`,
`connectivity.note` and issue actions describe the static evidence and expose
the hard gate's blind spots. A fine-pitch/escape-heavy board such as `0496`
reports high risk with localized reasons; a clean two-pin board reports low
risk. Fixed copper mapped into the board is part of the existing-copper
connection model; via feasibility (via-in-pad, touching-pad, hole spacing and
drill coverage) is checked by the hard gate's `fixed_input_drc`/`dfm_coverage`
checks rather than a separate `connectivity.via_feasibility` field.

`pin_escape` is the routing preflight: it builds the same obstacle maps and
passable-pin filter the router uses and counts connections that have no
passable source or target pin cell at the selected class width/clearance and
grid pitch. `unreachable_pin_refs` lists the distinct unreachable pins;
`by_class` and `top_components` localize the problem, `examples`
name the affected nets and pins, and a `pin_escape_unreachable` warning issue
appears when any connection is unreachable. Unreachable connections are not a
router budget problem at the planned grid: more negotiation time cannot start
them, while finer-grid refinement or pad-escape neckdown may still recover
some. When `pad_escape_width_um` is set, `pad_escape` reruns the filter at that
reduced width and reports `width_um`, reachable/unreachable counts,
`unreachable_pins`, `recoverable_connections` and `by_class`. A route result's
`pin_escape` reports what remains unreachable on its final grid and effective
width.

The `hard_gate_fixed_input_drc` message and `drc` report classify pad-pair
findings. Each blocking violation carries `fixed_input`, `component`/`pin`
(and `component2`/`pin2` when two pads are involved), and `same_footprint` /
`placement_fixable` flags, plus `class`/`class2` net-class names. Reports and summaries also expose
`new_copper_violations`, `fixed_input_clearance_violations`,
`same_footprint_violations` and `placement_fixable_violations` counts.
Same-footprint findings are mostly differential-pair/footprint geometry;
cross-footprint placement-fixable findings can be resolved by the layout
owner. A warning issue `fixed_input_drc_intra_footprint` calls out the
same-footprint share. The hard-gate and issue messages also account for the
remaining "other" findings (for example board-edge clearance) that are neither
intra-footprint nor placement-fixable, so the placement counts reconcile with
the total.

Deterministic ordering applies to every array, keyed by stable values.
Issues are localized where possible with `component`, `net` and
`location_mm`, and carry `code`, `severity`, `message` and `action`.

### Layout score

`layout_score` (`rurouting-layout-score/1`) is a router-aligned static
estimate of the probability that the current router policy completes all
residual connections within a finite `time_budget_ms`. It is included in
every BoardProfile: `inspect.layout`, `layout_profile.profile`,
`review.profile` and the `POST /layout-feedback` response. `layout_profile`,
`review` and `/layout-feedback` accept `time_budget_ms`; `inspect` always uses
the default 900000 ms. In `review`, the requested `time_budget_ms` feeds both
the layout score and `route_plan.budget`. The estimate models the default 90%
pad-escape neckdown; a configured `pad_escape_width_um` changes route results
and the `pin_escape.pad_escape` preflight but is not modeled in the completion
probability.

| Field | Meaning |
|-------|---------|
| `schema_version` | `rurouting-layout-score/1` |
| `semantics` | one-line meaning of the estimate |
| `time_budget_ms` | finite budget scored; default `900000` |
| `probability` | estimated completion probability, 0..1 |
| `percent` | integer percentage 0..100 |
| `band` | `likely` (>= 0.75), `possible` (>= 0.45), `unlikely` (< 0.45) or `blocked` (hard gate failed) |
| `probability_by_budget_ms` | probability at 60000, 300000, 900000, 1800000 ms and the requested budget |
| `structural_factor` | product of the pressure factors; 0 when the hard gate fails, 1 when there are no residual connections |
| `factors` | `{name, level, factor}` entries for `hard_gate`, `fine_pitch_escape`, `local_density`, `airwire_crossings`, `board_scale` and `time_budget` (or `hard_gate`, `connections`, `time_budget` with no residual connections) |
| `router_policy` | the default route policy used: `angle_restriction`, `fanout_enabled`, `max_grid_refinements`, `negotiation_rounds`, `optimizer_enabled`, `sequential_retry_enabled`, `via_in_pad`, `via_touching_pad` |
| `estimated` | `connections`, `layers`, base and planned grid pitch/cells, `grid_pitch_reason`, `grid_refinement_levels`, grid width/height, `grid_cells_per_layer`, `airwire_grid_steps`, `a_star_nodes_per_step`, `a_star_work_units`, `capacity_work_units`, `failure_pressure`, `work_units`, `throughput_units_per_second` and `estimated_route_ms` |
| `optimization` | `priority` (`required`, `recommended`, `consider` or `none`), `recommended` (boolean), `message` and `note` |
| `summary` | human-readable summary with percent, connections, budget, band and pressure reasons |
| `note` | advisory disclaimer: A* work and retry pressure are planning approximations, and route/DRC remain ground truth |

The estimate is aligned with the router pipeline: residual connections come
from the router connection model, the grid and refinement plan come from the
router's actual grid construction, the policy is the default route policy, and
the pressure factors mirror the static risk dimensions. `semantics` states the
estimate is the probability that the current router policy completes all
residual connections within `time_budget_ms`, from router connections,
planned-grid A* work, failure-pressure retries and layout pressure factors.
Baseline work is the A* corridor search implied by airwire HPWL at the planned
pitch (`airwire_grid_steps` times `a_star_nodes_per_step`, 400 nodes per step
in this build); expected negotiation and rip-up work is full-grid capacity
(`connections` times planned grid cells times layers) scaled by
`failure_pressure` (`1 - structural_factor`, or 1 when the hard gate fails).
`work_units` sums both, and `estimated_route_ms` divides that by a calibrated
throughput (2,000,000 work units per second in this build). For a
hard-gate-passing board with residual connections, the probability follows
`probability = structural_factor * (1 - exp(-time_budget_ms / estimated_route_ms))`;
`probability_by_budget_ms` shows the same estimate at shorter and longer
budgets. The model is static planning triage, not a runtime
prediction; the `note` marks A* work and retry pressure as planning
approximations and route/DRC as ground truth. Because the model is transparent,
callers can inspect the factors and work estimate instead of treating the score
as a black box.

Hard-gate failures set the hard-gate factor to 0, so `probability` and
`percent` are 0, `band` is `blocked`, `optimization.priority` is `required` and
`optimization.recommended` is true. A board with no residual connections and a
passing hard gate scores 1.0 (`likely`, priority `none`). Otherwise
`optimization.priority` is `recommended` below 0.45, `consider` from 0.45 to
below 0.75 and `none` at 0.75 or above; `optimization.recommended` is true for
`required` and `recommended`.

Because a hard-gate failure already zeroes every budget sweep entry, the
blocked summary does not list the requested time budget as another blocking
reason: adding time cannot unlock routing until the gate is fixed. The
`time_budget` factor is still reported for transparency. `review` recommends a
practical risk-tier budget (120000, 300000 or 900000 ms by tier), not the
larger `estimated_route_ms` value; for a long estimate the difference is
visible in `estimated.estimated_route_ms` and the budget sweep. A request below
the recommended tier budget is still reported with
`budget_below_recommendation` when routing is actually recommended.

`optimization.message` may advise improving the input layout externally and
re-running layout feedback; it never recommends internal placement search,
schematic generation or text-to-PCB. The `layout_score` is advisory only: it
is not a routability guarantee or an infeasibility certificate, its
calibration is intentionally lightweight, and route/DRC results remain ground
truth. Layout feedback does not rework the layout or move parts.

Reference values: `0496_kitspace_f-91w` reports 27% completion probability
(`unlikely`) at the default 900000 ms budget with
`optimization.priority: recommended` and external layout-improvement guidance;
a clean two-pin board reports 100% (`likely`, priority `none`). A recorded
local `0496` review still returns `route_with_tuning`; the 0.4.0 default
benchmark nonetheless routes `0496` at 83/83 with clean DRC (see
[0496 guidance](#0496-guidance), [Validation](#validation) and
[Benchmarks and performance](benchmarks.md)).

## Tools

The five routing/review tools and six job tools are available over stdio and
`POST /mcp`. `inspect` and `drc` are synchronous; `layout_profile` and `review`
are synchronous read-only tools; `route` is the only `/jobs` tool type. The
five routing/review tools return the common envelope above; the job tools
return the shared job snapshot (see [Job tool responses](#job-tool-responses))
and manage route-only jobs. `POST /layout-feedback` returns the
`layout_profile` result as a separate synchronous endpoint.

- `inspect`: parse a design and return layers, classes, keepouts, existing
  copper, explicit counts, sorted `component_refs`, `locked_components`,
  `fixed_copper` conversion counts and input `diagnostics`. `layout` carries
  the BoardProfile including `layout_score` at the default 900000 ms budget.
  It accepts `design`/`design_text`, optional `name`, fixed-copper options and
  the via DFM/drill mapping options (`via_drills_um`, `default_via_drill_um`,
  `via_in_pad`, `via_touching_pad`, hole clearances and
  `via_dfm_fixed_copper`), plus `ignore_net_classes` to scope its embedded
  profile; it writes no files.
- `layout_profile`: read-only static BoardProfile with `layout_score`. Accepts
  `design`/`design_text`, optional `name`, `fixed_copper_nets`/
  `fixed_copper_map`, via DFM/drill mapping options, `ignore_net_classes`,
  `time_budget_ms` (default 900000), and optional `output`/`manifest_output`.
  `output` writes the full tool result. It never routes, modifies the design or
  claims routability; its `layout_score.optimization` advice is external-layout
  triage only.
- `review`: read-only routing review. Accepts `design`/`design_text`, optional
  `name`, fixed-copper options, via DFM/drill mapping options,
  `ignore_net_classes`, `time_budget_ms`, `max_threads`, `memory_budget_mb`,
  `include_drc` (default true), `copper_to_edge_um`, optional `route_result`
  and `drc_result` objects, and optional `output`, `profile_output` and
  `manifest_output`. Its `profile` includes `layout_score` at the requested
  `time_budget_ms`; the same budget is the requested route budget. See
  [Review decisions and guidance](#review-decisions-and-guidance).
- `route`: the existing route tool. Its fields, success rule, partial/stop/
  cancel semantics and placement R&D options are unchanged; the result adds
  the common envelope, manifest and optional `manifest_output`. Verification
  is on by default (`verify_ses=auto`, with optional `ses_verification_output`):
  it re-reads the serialized SES, runs the independent exact DRC and in-memory
  comparison and adds `ses_verification`; `success` then also requires
  verification to pass. `verify_ses=false`/`never` disables it;
  `verify_ses=true`/`always` keeps it explicit.
  Route also accepts the portfolio fields `portfolio_enabled`, `portfolio_auto`,
  `portfolio_variants` and `portfolio_max_variants`. Racing is on by default in
  auto mode: the baseline runs first and G-Cell runs only on structurally hard
  boards, so routing output stays baseline-equivalent when G-Cell does not
  strictly win; see [Usage](usage.md#execution-lifecycle) and
  [Router architecture](router.md#portfolio-racing-auto-by-default).
  For long runs, `job_submit` accepts the same arguments asynchronously.
- `drc`: the existing DRC tool. It checks an input board (or a design with
  fixed-copper mapping) without routing, accepts `ignore_net_classes` to move
  fixed-input findings that involve an ignored class into
  `ignored_class_violations`, adds the common envelope, manifest and optional
  `manifest_output`, and writes its full result to `output` when given.
  Supplying `ses` (path) or `ses_text` (inline, mutually exclusive) verifies
  that emitted SES independently: the DRC fields then describe the design plus
  SES copper and `ses_verification` carries the structural, placement,
  fixed/routed-copper and DRC checks (there is no in-memory route comparison).
- `job_submit`: submit a route-only asynchronous job with the same route
  arguments plus optional `artifacts` (default false). Returns the queued job
  snapshot. With `artifacts=true`, requires server `artifact_dir`, inline
  `design_text` and no server path/output fields, matching `/jobs` artifact
  isolation. MCP wrapper for `POST /jobs`.
- `job_status`: read-only lookup of a job snapshot for `job_id`; once terminal,
  `result` is the route result with its envelope and manifest. MCP wrapper for
  `GET /jobs/<id>`.
- `job_stop` and `job_cancel`: request graceful stop or cooperative hard
  cancellation and return the updated snapshot. MCP wrappers for
  `/jobs/<id>/stop` and `/jobs/<id>/cancel`.
- `job_artifacts`: read-only artifact listing (`manifest` plus `kind`, `name`,
  `bytes`, `digest` and relative `url`). `job_artifact`: read one UTF-8 text
  artifact by basename with content and digest; non-UTF-8 artifacts return an
  error directing callers to the HTTP endpoint. MCP wrappers for
  `GET /jobs/<id>/artifacts[/<name>]`.

## Review decisions and guidance

A `review` result looks like this (abridged; `profile` also includes
`layout_score`):

```json
{
  "schema_version": "rurouting-agent/1",
  "tool": "review",
  "reason_codes": ["review_route_with_tuning", "risk_high_fine_pitch_escape"],
  "decision": "route_with_tuning",
  "summary": "High fine-pitch/escape risk; route with fanout, refinement and repair budget.",
  "profile": { "schema_version": "rurouting-profile/1", "...": "BoardProfile with layout_score" },
  "route_plan": {
    "route": true,
    "recommended_options": {
      "time_budget_ms": 900000,
      "max_threads": 0,
      "max_passes": 12,
      "max_ripups": 300,
      "keep_best_pass": true,
      "negotiation_rounds": 4,
      "max_grid_refinements": 2,
      "fanout_enabled": true,
      "fanout_min_pins": 12,
      "optimizer_enabled": true,
      "optimizer_passes": 2,
      "angle_restriction": "45_degree",
      "via_in_pad": false,
      "via_touching_pad": false,
      "hole_to_hole_clearance_um": 250,
      "hole_clearance_um": 250
    },
    "budget": {
      "recommended_time_budget_ms": 900000,
      "requested_time_budget_ms": null,
      "max_threads": 0,
      "memory_budget_mb": null
    },
    "stages": [
      "inspect", "drc", "route",
      "automatic_pad_escape_neckdown", "drc", "review"
    ],
    "rationale": [{ "code": "fine_pitch_escape_risk", "message": "..." }],
    "avoid": [{ "code": "route_passes_before_escape", "message": "..." }]
  },
  "issues": [
    {
      "code": "fine_pitch_escape_risk",
      "severity": "warning",
      "component": "U1",
      "net": null,
      "location_mm": { "x": 58.0, "y": -98.5 },
      "message": "...",
      "action": "..."
    }
  ],
  "next_actions": [
    {
      "code": "route_with_tuning",
      "tool": "route",
      "message": "Run route with the recommended options and reuse the same design input.",
      "reuse_input": true,
      "arguments": { "...": "recommended options" }
    }
  ],
  "drc_summary": {
    "included": true,
    "source": "computed",
    "clean": true,
    "violations": 0,
    "fixed_input_violations": 0,
    "ignored_class_violations": 0,
    "new_copper_violations": 0,
    "fixed_input_clearance_violations": 0,
    "same_footprint_violations": 0,
    "placement_fixable_violations": 0,
    "via_dfm_checked": true
  },
  "route_summary": null,
  "wrote": { "output": null, "profile": null, "manifest": null }
}
```

### Decision values

| Decision | Meaning |
|----------|---------|
| `route_now` | Low static risk; route with safe defaults. |
| `route_with_tuning` | Route with guidance: fanout/refinement/negotiation/repair options and a time budget. Used for moderate/high static risk, when the requested budget is below the recommendation, or when a supplied `route_result` is not clean. High static risk keeps this decision even when `layout_score` recommends external layout improvement. |
| `inspect_input` | Hard-gate input, netlist or integrity problem to inspect or fix before routing. |
| `fix_layout` | Hard-gate board outline, pad placement or fixed-input physical problem, or blocking DRC violations, to fix before routing. |

Hard-gate classification uses error-severity reasons only. Warning reasons such
as `hard_gate_dfm_coverage` remain in `hard_gate.reasons`, `reason_codes` and
`issues`, but do not override a physical `hard_gate_fixed_input_drc` error (or
turn it into `inspect_input`). With `ignore_net_classes`, fixed-input findings
that involve an ignored class are reported as `ignored_class_violations` and a
non-blocking `hard_gate_ignored_class_drc` warning instead of an error.
Routing-intent physical nets (`pourNets`, `fixedObstacleNets`,
`__ROUTING_NO_NET_OBSTACLES__`) stay in real `hard_gate_fixed_input_drc` error
counts even when their class is also ignored; they are still absent from
residual connections and `routing.unrouted`.

Review decisions are DSN routing guidance only. They contain no internal
placement search, schematic, text-to-PCB or global placement fields or
recommendations, and `next_actions` never points at a placement workflow.
In M0, high static risk takes precedence over a clean supplied `route_result`,
so post-route `review` can still report `route_with_tuning`; the clean outcome
is available in `route_summary.assessment` and callers must not reroute solely
because of that decision (the limitation is recorded in issue #62; no
reroute-suppression change is currently planned).
External layout-improvement advice lives only in
`profile.layout_score.optimization`; acting on it is the caller's decision
outside rurouting, and the review does not move parts.

### route_plan

| Field | Meaning |
|-------|---------|
| `route` | Whether routing is recommended now. |
| `recommended_options` | For `route_now`/`route_with_tuning`: route-arguments object to pass to `route` unchanged; covers budget, pass/rip-up guards, negotiation, grid refinement, pad-escape width, fanout, optimizer and angle/via DFM fields as needed. Input `pad_escape_width_um`, via-DFM and intent fields are preserved. Empty for non-routing decisions. |
| `budget` | `recommended_time_budget_ms`, `requested_time_budget_ms`, `max_threads` and `memory_budget_mb`. |
| `stages` | Ordered stages the review recommends. `route_with_tuning` uses `inspect`, `drc`, `route`, `automatic_pad_escape_neckdown`, `drc`, `review`; other decisions use shorter stage lists such as `inspect`, `drc`, `route`, `drc`, `review` for `route_now`, or `inspect`, `fix_input`, `review` for `inspect_input`. |
| `rationale` | `code`/`message` entries explaining the decision from the profile. |
| `avoid` | `code`/`message` entries naming options or approaches not worth spending budget on. |

### Issues and next actions

`issues` mirrors the profile issues and adds the review's action guidance.
`next_actions` entries contain `code`, `tool`, `message`, `reuse_input` and
`arguments`. When `reuse_input` is true, call the named tool with the same
design input and the supplied arguments. Current decisions point at `route`
for `route_now`/`route_with_tuning`, `inspect` for `inspect_input` and `drc`
for `fix_layout`. `drc_summary` is present when `include_drc` is true or
`drc_result` was supplied; `source` is `computed` or `provided` and the summary
reports `clean`, `violations`, `fixed_input_violations`,
`ignored_class_violations`, `new_copper_violations`,
`fixed_input_clearance_violations`, `same_footprint_violations`,
`placement_fixable_violations` and `via_dfm_checked`; the four classification
counts are omitted when a caller-supplied legacy DRC summary lacks them.
Otherwise `drc_summary` is
`null`. `route_summary` is
present when `route_result` is supplied and summarizes `status`, `success`,
connections/routed/unrouted, `drc_violations`, `fixed_input_violations`,
`new_copper_violations`, `fixed_input_clearance_violations`,
`new_copper_clean`, `unreachable_connections`, `stop_reason` and an
`assessment` of `clean`, `incomplete`, `drc_failed` or `failed` (the new
counts, `new_copper_clean` and `unreachable_connections` are omitted when a
caller-supplied legacy route result lacks them); otherwise it
is `null`. When `drc_failed` comes from fixed-input findings only
(`new_copper_clean: true`), the summary and reason codes say that no new
copper violations were introduced, and a `route_result_fixed_input_drc`
reason code distinguishes it from a route that introduced new copper DRC.

### 0496 guidance

`0496_kitspace_f-91w` is the reference high-risk board: two layers, a QFN-64
at 0.5 mm pitch and dense fanout. Its profile reports high fine-pitch/escape
and local-density risk with localized reasons (`risk_high_fine_pitch_escape`,
`fine_pitch_escape_risk`). At the default 900000 ms budget, `layout_score`
reports 27% completion probability (`probability` 0.273), band `unlikely`,
`structural_factor` 0.28, `failure_pressure` 0.72 and `estimated_route_ms`
about 244575 ms (about 245 s); `probability_by_budget_ms` is 0.061 at 60000 ms,
0.198 at 300000 ms, 0.273 at 900000 ms and 0.28 at 1800000 ms. The score has
`optimization.priority: recommended` with `recommended: true` and guidance to
improve the input layout externally if it can be changed.

`review` still returns `route_with_tuning` with fanout, escape and repair
emphasis. The plan enables fanout, favours best-pass retention and refinement,
budgets a larger route time, and its `avoid` guidance warns against spending
budget on extra passes before fanout/escape and repair. It never recommends
internal placement search, global placement, schematic changes or text-to-PCB.
If the layout can be edited externally, the caller may improve it and re-run
layout feedback before routing; otherwise the caller routes with the reviewed
plan and expects the result the route actually reports.

This is guidance about existing options, not tuning: the agent layer does not
change the default policy. Under the default 45-degree rule and policy
defaults, the 0.4.0 benchmark routes `0496` at 83/83 with clean DRC (see
[Benchmarks and performance](benchmarks.md)); the 27% static score is triage
evidence, not a prediction of the route outcome. `layout_score` remains a
static estimate; route and DRC results are ground truth (see
[Validation](#validation)). A hard-gate failure is handled earlier:
`layout_score` is `blocked`/`required`, and `review` does not route
(`fix_layout` for layout or fixed-input physical failures, `inspect_input` for
input or netlist integrity failures). A clean two-pin board still gets a
low-risk decision such as `route_now` with a likely score and no layout
rework indicated.

## Local MCP and hosted HTTP

| Surface | Endpoint | Scope | Progress and cancellation |
|---------|----------|-------|---------------------------|
| Local stdio MCP | `rurouting mcp` | five routing/review tools + six job tools | `notifications/progress` and `notifications/cancelled` per request for `route`; job tools poll `job_status` |
| Hosted HTTP MCP | `POST /mcp` (alias `POST /v1/mcp`) | five routing/review tools + six job tools | synchronous JSON-RPC; no server-to-client notification stream; job tools poll `job_status` |
| MCP job lifecycle | `job_submit`, `job_status`, `job_stop`, `job_cancel` | route-only async jobs, shared with `/jobs` | poll `job_status`; `job_stop`/`job_cancel` return the updated snapshot |
| MCP job artifacts | `job_artifacts`, `job_artifact` | route artifacts only | read-only; `job_artifact` returns UTF-8 text content |
| Hosted layout feedback | `POST /layout-feedback` | synchronous `layout_profile` result with `layout_score`; not a job | synchronous; no job id, progress or cancellation |
| Hosted route jobs | `POST /jobs` | `route` only (legacy route arguments or `tool: "route"` envelope) | `GET /jobs/<id>` progress, `POST /jobs/<id>/stop` and `/cancel` |
| Hosted route artifacts | `GET /jobs/<id>/artifacts[/<name>]` | route artifacts only | read-only |

Local and hosted MCP expose the same tools, input/output schemas and result
shapes, including the same `rurouting-agent/1` envelope, manifest,
BoardProfile, `layout_score` and review decisions, plus the same job snapshots
and artifact shapes. Job state is server-process state shared with `/jobs`; the
`/mcp` HTTP transport remains stateless. `layout_profile` over MCP
and `POST /layout-feedback` return the same `layout_profile` result shape and
the same profile/score for the same input; the endpoint accepts no output
paths, so its `wrote` paths are null, while `layout_profile` can write its
profile and manifest files when given explicit paths. Local and hosted `/mcp`
parity is covered by the Rust tests described in [Validation](#validation).
Transport-specific differences are expected in `wrote` paths (server-local or
per-job paths on hosted runs) and in artifact URLs.

Synchronous MCP calls (`inspect`, `drc`, `layout_profile`, `review`) and
`POST /layout-feedback` bypass route-job admission, worker and queue limits
and never block `/jobs`. `job_submit` uses the same route admission, worker and
queue limits as `/jobs`; `job_status`/`job_stop`/`job_cancel`/`job_artifacts`/
`job_artifact` are read/control calls on the shared registry. Prefer the MCP
job tools for hosted MCP clients; route-only `/jobs` remains the HTTP API for
non-MCP clients. `drc`, `inspect`, `layout_profile` and `review` are not `/jobs`
tools.

## Hosted layout feedback

### Endpoint and inputs

`POST /layout-feedback` is a synchronous JSON endpoint in the same Rust binary
as the MCP server. It is not an MCP tool and not a `/jobs` job. It accepts the
same design inputs as `layout_profile`: exactly one of `design` (with any
`+`-joined supplements) or `design_text`, optional `name`,
`fixed_copper_nets`/`fixed_copper_map`, `ignore_net_classes`, and
`time_budget_ms` (default 900000). It accepts no output paths
(`output`/`manifest_output` are rejected), writes no files and returns the
`layout_profile` result (`rurouting-agent/1` envelope, `tool:
"layout_profile"`, `profile` including `layout_score`, manifest and null
`wrote` paths).

The endpoint requires `Content-Type: application/json` and an `Accept` header
that allows JSON (defaults apply when `Accept` is absent). Invalid JSON or
invalid arguments return `400 Bad Request`; a successful call returns `200 OK`
with the result. `OPTIONS` preflight is supported and unauthenticated; only
`POST` is accepted (other methods return `405 Method Not Allowed` with
`Allow: POST, OPTIONS`). When `RURUTING_MCP_TOKEN` is set, the endpoint requires
`Authorization: Bearer <token>` like the MCP and `/jobs` endpoints.

`GET /health` advertises `capabilities.layout_feedback: true` and
`capabilities.layout_feedback_endpoint: "/layout-feedback"`; the agent card
advertises `capabilities.layoutFeedback: true` and
`endpoints.layoutFeedback: "/layout-feedback"`.

### Separate from route jobs

`POST /layout-feedback` is synchronous and independent of the route job
system. It never creates a `/jobs` entry, never appears in `GET /jobs/<id>`,
and never consumes route admission: it does not count against
`max_active_jobs` or `max_queue_length`, does not reserve shared worker
threads or the soft memory admission budget, and does not wait for queued or
running route jobs. It is still subject to the server's HTTP request limits
(headers, body size, connections and socket timeouts) and authentication.
Its `time_budget_ms` selects the layout-score horizon only; it is not a route
execution budget. Use MCP `job_submit` (or route-only `/jobs` for non-MCP HTTP
clients) for routing; use `/layout-feedback` or the synchronous
`layout_profile`/`review` MCP tools for layout feedback and review.

## Hosted route jobs and artifacts

The MCP job tools wrap these endpoints and share the same server-side job
registry, admission limits and artifact directory. For MCP clients,
`job_submit` accepts the flat route arguments plus an optional `artifacts`
boolean and builds the route envelope internally; `job_status`, `job_stop`,
`job_cancel`, `job_artifacts` and `job_artifact` mirror the HTTP
status/stop/cancel/artifact operations. `/jobs` and the artifact download
endpoints remain available for non-MCP HTTP clients.

### Job envelope

`POST /jobs` accepts route jobs only. It keeps the legacy body (route
arguments directly) and also accepts a route envelope:

```json
{
  "tool": "route",
  "arguments": { "...": "route arguments" },
  "artifacts": false
}
```

`tool` must be `"route"`; any other value is rejected with `400 Bad Request`
and a message pointing to `/layout-feedback` for layout feedback. `drc`,
`inspect`, `layout_profile` and `review` are not accepted as job tools; use
`/mcp` or stdio for them. `arguments` is validated against the route input
schema (a `job_config` reference is allowed for non-artifact route jobs);
`artifacts` is a boolean (default false). Unknown envelope fields are rejected.
A body containing `tool`, `arguments` or `artifacts` is treated as an envelope;
any other object is handled as legacy route arguments. Successful submission
returns `202 Accepted` with the job snapshot.

`GET /jobs/<id>` returns `job_id`, `tool`, `status`, `cancel_requested`,
`stop_requested`, `stop_reason`, `progress`, `elapsed_ms`, `checkpoint`,
`last_checkpoint_ms`, `status_url`, `stop_url`, `cancel_url`, `result` or
`error`. For route-only jobs, `tool` is `route` and `result` is the route
result with its manifest. When the server has artifact storage configured, the
snapshot also carries `artifacts_url`.

The MCP `job_submit`, `job_status`, `job_stop` and `job_cancel` tools return
the same snapshot shape. `job_submit` accepts route arguments directly (rather
than a `tool`/`arguments` envelope) plus `artifacts`; `artifacts=true` has the
same inline-`design_text` and `artifact_dir` requirements as `/jobs`, and
rejects server path and output fields. `job_submit` without artifacts accepts
the normal route inputs, including `design` paths and `job_config`.

### Artifact layout

Set a hosted artifact root with `--artifact-dir <path>` or the server config
`artifact_dir`. Requesting `"artifacts": true` without a configured root is a
`400 Bad Request`. Route artifact jobs accept inline `design_text` only and
reject server filesystem path fields (`design`, `job_config`, `fixed_copper_map`,
and explicit output paths such as `output`, `drc_output`, `manifest_output`,
`profile_output`, checkpoint and placement outputs). Outputs are assigned and
confined to `<artifact_dir>/<job_id>/`:

| Tool | Files |
|------|-------|
| `route` | `route.ses`, `route.drc.json`, `manifest.json` |

Route artifacts are the only job artifacts: there are no `layout_profile` or
`review` artifact jobs, because `/jobs` accepts `route` only. `layout_profile`
and `review` can still write their normal explicit output files when called
synchronously over `/mcp` or stdio with server-local paths. For a route
artifact job, `manifest.artifacts` lists the `route.ses` and `route.drc.json`
records and `manifest.json` is named in `wrote`; the primary result output
and the manifest itself are never listed as their own artifacts.

### Artifact endpoints

- `GET /jobs/<id>/artifacts` returns the job's `manifest` plus an `artifacts`
  list with `kind`, `name`, `bytes`, `digest` and a download `url` for each
  file in the job directory (including `manifest.json`).
- `GET /jobs/<id>/artifacts/<name>` returns the artifact bytes: JSON for
  `.json`, UTF-8 text for `.ses`, otherwise `application/octet-stream`.
  Downloads are limited to top-level file names in that job's directory.
- Unknown job ids or unconfigured artifact storage return `404`. A job that
  did not request artifacts has no job directory, even when the server has an
  artifact root configured. Artifact endpoints expose route artifacts only.
- MCP `job_artifacts` returns the same listing as `GET /jobs/<id>/artifacts`.
  MCP `job_artifact` returns one listed artifact as UTF-8 text with
  `content_type`, `encoding` and `content`; it only accepts basenames from the
  job directory listing. Non-UTF-8 artifacts are rejected and must be
  downloaded through `GET /jobs/<id>/artifacts/<name>`.

## Authentication and isolation

- **Bearer token.** Set `RURUTING_MCP_TOKEN` in the server environment (never
  in config files or job bodies). When set, `/mcp`, `/v1/mcp`, `/jobs`, every
  `/jobs/<id>...` path (including stop, cancel and artifact downloads) and
  `POST /layout-feedback` require `Authorization: Bearer <token>`. `OPTIONS`
  preflight stays unauthenticated; `GET /health` and
  `GET /.well-known/agent.json` remain public metadata. MCP job tools inherit
  `/mcp` authentication and expose the same shared job registry. Binding a non-loopback
  address without a token logs a warning.
- **Network origins.** `Origin` headers are restricted to loopback hosts and
  CORS echoes only a validated origin.
- **Request and job limits.** Configurable header/body/connection/socket
  limits bound every HTTP request, including `/layout-feedback`. Route jobs are
  additionally bounded by active-job and queue limits, a shared thread budget,
  a soft memory admission budget, and default/maximum job time budgets; clamps
  and defaults are reported in `diagnostics`. `layout-feedback` and
  synchronous MCP tools bypass route admission and never block `/jobs`; their
  `time_budget_ms` is not a route budget. `time_budget_ms` on a route job
  covers post-admission execution, not queue wait. `job_submit` uses the same
  admission, queue and worker limits as `/jobs`; job status/control/artifact
  tools do not consume admission slots. Full server settings are in
  [Usage](usage.md#configuration).
- **Artifact isolation.** Route artifact jobs take inline design text only,
  reject server filesystem paths, and write only `route.ses`,
  `route.drc.json` and `manifest.json` inside their per-job directory.
  Artifact downloads address a job id and top-level file name, so a caller
  cannot select a file outside that directory. MCP `job_artifact` applies the
  same listing restriction and returns text content only; MCP job tools share
  the same job registry and artifact root as `/jobs`. Job history is retained in
  memory up to the server cap; files under `artifact_dir` persist until the
  operator removes them.
- **Path semantics.** Non-artifact MCP calls and `/layout-feedback` resolve
  `design`, `job_config` and output paths on the server host. Hosted callers
  that cannot share a filesystem with the server should use artifact route
  jobs (`job_submit` with `artifacts: true`) with `design_text`, or send inline
  `design_text` to `/layout-feedback` and the MCP tools. `job_submit` with
  `artifacts: false` keeps normal server-path semantics.
- **Logging.** Server logs go to stderr and never include the bearer token or
  inline design text.

## Budgets, stop and cancellation

- **Two uses of `time_budget_ms`.** On `route` (and route jobs) it is a
  cooperative wall-clock route budget checked at safe boundaries; the server
  resolves it through defaults and caps and reports the result. On
  `layout_profile`, `/layout-feedback`, `review` and `inspect.layout` it sets
  the layout-score horizon (default 900000; `inspect` uses the default). In
  `review`, the requested budget is used for both the layout score and
  `route_plan.budget`. When a route budget expires it returns `status:
  "partial"` and `stop_reason: "time_budget"` with the best complete snapshot;
  the optimizer is skipped on partial results. The layout-feedback budget never
  schedules, starts or stops route execution.
- **Fallback stages need a completed negotiation.** The same-grid sequential
  retry, finer-grid refinement levels and pad-escape neckdown run only after
  the negotiation rounds finish. A time-budget stop inside those rounds returns
  before them and reports `fallback_skipped_time_budget`; raise
  `time_budget_ms` if those stages should run.
- **Review budget guidance.** For `review`, pass a requested budget to see
  whether it meets `route_plan.budget.recommended_time_budget_ms`; a lower
  request can yield `route_with_tuning` with budget guidance. The same budget
  is reflected in the layout score and `probability_by_budget_ms`.
- **Graceful stop.** MCP `job_stop` or `POST /jobs/<id>/stop` sets
  `stop_requested`. A queued
  route job leaves the queue without running. A running job stops at the next
  safe boundary, retains the global-best snapshot, runs DRC, writes the
  configured outputs and ends with `status: "partial"` and
  `stop_reason: "user_stop"`. Repeating stop or stopping a terminal job is a
  no-op.
- **Hard cancellation.** Over stdio, `notifications/cancelled` with a matching
  request id cancels a synchronous route call; MCP `job_cancel` or HTTP
  `POST /jobs/<id>/cancel` cancels a job. Hard cancellation returns
  `status: "cancelled"` with the best
  snapshot, skips DRC and writes no outputs or manifest. A queued job leaves
  the queue at admission.
- **Priority.** Hard cancel wins over graceful stop, which wins over the
  time-budget deadline. The CLI has no graceful-stop signal: `SIGINT`
  terminates the process, and the last valid checkpoint remains usable.
- **Memory budget.** `memory_budget_mb` is a deterministic admission and
  grid/search preflight budget, not an OS hard limit.
   With portfolio racing enabled (the default auto policy), the estimate
   reserves one retained champion result per extra selected variant, not extra
   map or search buffers; skips are decided after the baseline, so the reserve
   is sized from selected variants.
- **Checkpoints.** For long runs, `checkpoint_on_best`,
  `checkpoint_interval_ms`, `checkpoint_drc`, `checkpoint_output` and
  `checkpoint_drc_output` persist the live global-best snapshot atomically
  with a `.status.json` sidecar. Checkpoints never regress to a lower-routed
  pass. Stop and cancellation are lifecycle operations on route jobs;
  synchronous routing/review MCP tools and `POST /layout-feedback` are short
  calls with no job id or stop/cancel surface, while `job_status`/`job_stop`/
  `job_cancel` provide the job surface.

## Output paths

Explicit paths are the only files a tool writes; omitted paths mean no file is
written. `wrote` reports what was written, and `manifest.artifacts` lists the
supporting files with digests. Primary outputs and the manifest itself are
named in `wrote`, not in `manifest.artifacts`.

| Tool | Output arguments | `wrote` keys |
|------|------------------|--------------|
| `route` | `output` (SES), `drc_output`, `manifest_output`; optional `placement_report_output`, `adjusted_dsn_output`, `adjusted_pcb_output`, `ses_verification_output` | `session`, `drc`, `placement_report`, `adjusted_dsn`, `adjusted_pcb`, `ses_verification`, `manifest` |
| `drc` | `output`, `manifest_output` | `output`, `manifest` |
| `layout_profile` | `output`, `manifest_output` | `output`, `profile` (same path), `manifest` |
| `review` | `output`, `profile_output`, `manifest_output` | `output`, `profile`, `manifest` |
| `inspect` | none | no `wrote` field |
| `POST /layout-feedback` | none (rejected) | `output`, `profile`, `manifest` are all null |

Paths in one call must be distinct: `review` rejects equal `output`,
`profile_output` and `manifest_output`; `layout_profile` and `drc` reject
`output == manifest_output`; `route` rejects `manifest_output` equal to any
of its written `wrote` outputs (SES, DRC, placement report, adjusted DSN/PCB,
SES verification report). `ses_verification_output` requires verification to be enabled
(`verify_ses` is not `false`/`never`).
A violation is an argument error before files are written.
`include_session: true` on `route` returns the SES text in the result instead
of relying on a file.

The six job tools are control-plane wrappers and take no output or manifest
arguments. `job_submit` accepts route output arguments only when
`artifacts=false`; artifact jobs assign server-managed paths and are read back
with `job_artifacts`/`job_artifact`. `job_submit` does not itself write files.

Hosted route artifact jobs reject client output paths and assign the per-job
paths listed in [Artifact layout](#artifact-layout). Read
`job_artifacts` or `GET /jobs/<id>/artifacts` rather than assuming file names;
`job_artifact` returns UTF-8 text content and the HTTP download endpoint
remains available. For non-artifact hosted route jobs, `wrote` paths are
relative to the server's working directory or job file, so the caller must
share that filesystem.
`POST /layout-feedback` accepts no output paths and writes no files.

## Safety defaults and limitations

Route defaults are unchanged by the agent layer:

| Setting | Default |
|---------|---------|
| `angle_restriction` | `45_degree` |
| `via_in_pad`, `via_touching_pad` | `false` |
| `hole_to_hole_clearance_um`, `hole_clearance_um` | `250` |
| `via_dfm_fixed_copper` | `warn` |
| `optimizer_enabled` | `true` |
| `fanout_enabled` | `false` |
| `bga_escape`, `bga_escape_min_pads` | `off` (opt-in), `16` |
| `diff_pair_routing`, `diff_pair_meander` | `auto` (only with explicit `rurouting-diff-pairs/1` metadata) |
| `teardrops_enabled` | `false` |
| `octilinear_style_enabled` | `false` |
| `placement_enabled` | `false` |
| `verify_ses` | `auto` |
| adaptive grid refinement | up to 2 finer levels |
| GPU hybrid search (`gpu_search_policy`, `gpu_search_enabled`, `gpu_search_min_nodes`, `gpu_search_mode`) | `auto` (`states >= 2.5M` or `connections >= 40`), 400000 nodes, `prune` |

`layout_score.time_budget_ms` defaults to `900000` for `layout_profile`,
`/layout-feedback`, `review` and `inspect`. Missing drill data appears as a
`hard_gate_dfm_coverage` warning in the BoardProfile hard gate
(`via_drill_unknown` in `drc`/route diagnostics);
`review.drc_summary.via_dfm_checked` and
`drc.effective_options.via_dfm_checked` are false until drills are mapped.
Supplying `via_drills_um`, `default_via_drill_um` or KiCad project/net-class
drills clears that warning. Fixed input copper is reported but never rewritten.

BGA escape and differential pairs:

- `bga_escape=auto` (opt-in; default `off`) is a geometry-only stage: when a component's single-layer
  SMD pads form a regular lattice with interior pads, the router escapes those
  pads outer-ring-first with radial-outward stub+vias and reports the result in
  `routing.bga_escape` (null when the stage did not run). Boards without such
  geometry are unchanged; `on` forces the planner on dense pad groups and
  `off` disables it. The stage does not infer component roles from names and
  is not a joint BGA layer/lane escape planner.
- Differential-pair membership is never inferred from net names. Pass an
  explicit `rurouting-diff-pairs/1` document through `diff_pairs` or
  `diff_pairs_file` (or `--diff_pairs`/`--diff_pairs_file` on the CLI) with
  `pairs: [{name?, a, b, gap?, width?, target_skew?}]` in micrometres. If a
  caller asks for differential-pair routing without metadata, ask for the pair
  list and constraints instead of guessing from names. `diff_pair_routing`
  and `diff_pair_meander` (both `auto`) apply pair width, leader-first
  ordering, a soft follower guide and shorter-net meander equalization when
  metadata is present; `routing.diff_pairs` reports length, skew before/after,
  target, exact minimum gap, coupling ratio and meander status per pair (null
  without metadata). Report residual skew or low coupling honestly; the nets
  are not routed as one simultaneous coupled object, and a declared gap above
  the pairwise class clearance or a pair width outside the class/default width
  bounds is rejected before routing.

Agent
guidance defaults are: inspect and run layout feedback before routing; use
`layout_score` to decide whether external layout rework is worthwhile; pass
reviewed options unchanged; request explicit outputs; bound long routes with a
time budget; prefer MCP job tools (`job_submit`, `job_status`, `job_stop`,
`job_cancel`, `job_artifacts`, `job_artifact`) or, for non-MCP HTTP clients,
route-only `/jobs` for hosted progress and stop; and report partial, unrouted or
DRC results truthfully.

Limitations:

- **DSN routing only.** No schematic capture, schematic generation, text-to-PCB
  conversion, netlist synthesis or global placement, and no internal placement
  search recommendation. Placement micro-adjustment is an opt-in engine R&D
  feature for an existing placement; it is not exposed as a review decision or
  next action and the agent workflow never requires it. `layout_score` may
  advise improving the input layout externally, but the agent workflow and
  layout feedback do not edit layouts or move parts; any external layout rework
  is the caller's action.
- **Advisory score, no routability guarantee.** The BoardProfile and
  `layout_score` are static preflight evidence, not a routability probability
  guarantee or an infeasibility certificate. The model is deliberately
  lightweight, uses a calibrated static throughput, and can be wrong in either
  direction; route and DRC results are ground truth. The hard gate does not
  check plane topology, footprint body keepouts, thermal/EMI or manufacturing
  sign-off. The crossing estimate uses straight airwire intersections.
  Connectivity counts use the router connection model, not a routing proof.
- **No completion guarantee.** High fine-pitch/escape risk guidance, even with
  external layout improvement, can still finish with unrouted connections;
  `layout_score` is an estimate, not a promise. A high static-risk score does
  not imply failure: the 0.4.0 default benchmark routes `0496` at 83/83, so
  treat the score as triage rather than a verdict. Geometry-based BGA
  escape/fanout covers detected BGA-like pad arrays, but joint BGA layer/lane
  planning and every dense pad field are not solved by the guidance;
  differential pairs need explicit metadata and are coupled softly with a
  meander post-pass, not routed as one simultaneous object; see
  [Router limitations](router.md#limitations).
- **Router DRC is not manufacturing sign-off.** Confirm output with the
  downstream KiCad or fabrication workflow. Missing drill data, absent
  footprint body checks and fixed-input findings limit what the router DRC
  can claim. The independent SES verifier shares the same exact `src/drc.rs`
  engine and checks the serialized SES round-trip against the reloaded design;
  it is not a second DRC implementation and does not replace external KiCad
  sign-off. Standalone `drc` with `ses`/`ses_text` has no in-memory route to
  compare; route-time verification does. Verification is silent for bare CLI
  routes (`-do` only) and does not change SES bytes or pure-route output/exit
  status; `verify_ses=false`/`never` restores the pre-verification shape.
- **Default rules constrain output.** The 45-degree rule, via DFM defaults and
  fixed-copper preservation can raise wirelength or leave connections unrouted
  compared with relaxed overrides. Overrides are caller choices, not review
  defaults.
- **Transport and job limits.** `POST /jobs` accepts `route` only; `drc`,
  `inspect`, `layout_profile` and `review` are synchronous via `/mcp` or stdio.
  The MCP job tools (`job_submit`, `job_status`, `job_stop`, `job_cancel`,
  `job_artifacts`, `job_artifact`) wrap the same route-only job registry;
  `job_submit` accepts route arguments plus `artifacts`, while artifact jobs
  still require inline `design_text` and `artifact_dir`. `/mcp` remains
  stateless per request with no progress stream, so job progress is obtained by
  polling `job_status`; artifact files persist under the configured root until
  the operator removes them. Non-artifact hosted paths must be valid on the
  server host.

## Example agent skill

[.agents/skills/dsn-routing-agent/SKILL.md](../.agents/skills/dsn-routing-agent/SKILL.md)
is a ready-to-adapt skill for an agent runtime that drives rurouting over MCP
or hosted HTTP. It encodes the safe workflow, layout-score and external layout
decision, MCP job submission/status/stop/cancel and artifact retrieval, budget
behavior, explicit route artifacts, 0496-style guidance, and the
no-internal-placement rule. Use it as a template: load the
instructions into the agent, point it at the local or hosted server, and keep
the reporting requirements. The skill does not start a server or bypass server
authentication; configure the server as described in [Usage](usage.md).

## Validation

The agent contract is covered by Rust tests (`cargo test`): envelope and schema
checks, BoardProfile/`layout_score` behavior, local-vs-hosted `/mcp` parity,
route-only `/jobs` and route artifacts, `/layout-feedback` separation and
authentication, MCP job submit/status/stop/cancel/artifact tools over stdio and
hosted MCP (including artifact retrieval and isolation errors), and the
optional local `0496` reference case when reference data is present.

Recorded local checks on `0496` report high static risk, a 27% completion score
(`unlikely`) at the default 900000 ms budget with external layout improvement
recommended, and `review` returning `route_with_tuning`; the 0.4.0 default
benchmark routes `0496` at 83/83 with clean DRC in 914.49 s on the default
harness with CPU obstacle-map rasterization (631.113 mm, 90 vias, 526 tracks;
see [Benchmarks and performance](benchmarks.md)). There is no external
evaluation harness or Python runner in this repository, and no layout benchmark
tables are maintained here; router benchmark results are in
[Benchmarks and performance](benchmarks.md).

At the v0.3.0 baseline, development validation ran profile/review on all 247
D* boards (D2 128, D3-A 99, D3-B 10, D3-C 10) with their supplemental KiCad
project/PCB inputs: 0 errors and 0 nondeterministic results across repeated
calls; at that time only `0045` reported `fix_layout`, and `0496` reported
27% (`unlikely`, `route_with_tuning`). The subsequent exact-clearance
boundary fix makes `0045`'s only fixed-input finding legal, so the local
`0045` reference now passes the hard gate at 97% (`likely`, priority
`none`). Re-running all 247 boards after the fix produced 0 errors and 0
nondeterminism; only `0045` changed (`fix_layout` ->
`route_with_tuning`, 97% `likely`), while the other 246 boards kept identical
decisions, scores, DRC counts and recommended budgets against `ecb671a`.
Those profile/review decisions depend on the static model and the default
policy, which the 0.4.0 router/dense-bus work did not change; the default
route output changed as recorded in
[Benchmarks and performance](benchmarks.md) (D3-C 10/10 and D3-C* 10/10).

## Related pages

- [Usage](usage.md): installation, input formats, CLI, MCP server and server
  limits.
- [Benchmarks and performance](benchmarks.md): measured router results and
  scoring caveats.
- [Router architecture](router.md): routing algorithm, DRC and limitations.
- [PCBWorld-Bench harness](../bench/pcbworld/README.md): benchmark runner.
