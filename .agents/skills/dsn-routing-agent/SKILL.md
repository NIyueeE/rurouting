---
name: dsn-routing-agent
description: Route an existing Specctra DSN or KiCad JSON board with rurouting's MCP agent workflow (inspect, layout feedback/layout_score, review, route or job_submit/job_status, drc, review/artifacts), using explicit artifacts, bounded budgets and no internal placement search.
---

# DSN routing agent

Use this skill when asked to route or review an existing board that is
available to rurouting as Specctra DSN (`.dsn` plus optional `.rules`,
`.kicad_dru`, `.kicad_pro`, `.kicad_pcb` supplements) or KiCad JSON. This is a
DSN-routing workflow only: do not generate schematics, synthesize a board from
a text description, propose or enable internal placement search or global
placement, or claim the agent workflow can move parts. Any layout rework
happens externally; rurouting gives advisory `layout_score` triage and routes
the layout it is given.

The full contract is in `docs/agent.md`. Server setup, input formats and
transport details are in `docs/usage.md`.

## Setup and transport

- Local: run `rurouting mcp` over stdio. Progress notifications and
  `notifications/cancelled` are available per request.
- Hosted: run `rurouting mcp --http <address> --artifact-dir <path>` (or set
  `artifact_dir` in `rurouting-server/1` config). Use `POST /mcp` for
  synchronous calls. For long routes prefer the MCP job tools: `job_submit`
  then poll `job_status`; use `job_stop`/`job_cancel` and
  `job_artifacts`/`job_artifact` for control and artifacts. Route-only
  `/jobs` and its artifact endpoints remain available for non-MCP HTTP
  clients; `POST /layout-feedback` is the non-MCP synchronous layout-feedback
  endpoint.
- If the server sets `RURUTING_MCP_TOKEN`, send
  `Authorization: Bearer <token>` on `/mcp`, `/jobs`, `/jobs/<id>...` and
  `POST /layout-feedback`. MCP job tools inherit `/mcp` authentication. Read the
  token from the environment; never put it in
  job bodies, design files or output text.
- Keep one design input for the whole flow. Record `input.content_digest` from
  the first call and confirm it does not change. Route artifact jobs require
  inline `design_text` and reject server paths.

## Safe workflow

Follow `inspect -> layout feedback -> external layout decision -> review ->
route -> drc -> review/artifacts` unless the caller explicitly asks for a
subset.

1. **Inspect.** Call `inspect` first. Read layers, net classes, keepouts,
   existing copper, `component_refs`, `locked_components`, `fixed_copper`
   counts and `diagnostics` such as `fixed_copper_exported_as_keepout`.
   `inspect.layout` already contains the BoardProfile and `layout_score` at the
   default 900000 ms budget. Use class names from the result for
   `ignore_net_classes` (and `priority_net_classes` on `route`).
2. **Layout feedback.** Call `layout_profile` (or the hosted synchronous
   `POST /layout-feedback`) with the design and an optional `time_budget_ms`
   (default 900000). Read `profile.layout_score`:
   - `probability`/`percent` and `band`: `likely`, `possible`, `unlikely` or
     `blocked`;
   - `optimization.priority` (`required`, `recommended`, `consider`, `none`),
     `recommended`, `message` and `note`;
   - `factors`, `router_policy`, `estimated` and `probability_by_budget_ms`.
   Treat this as advisory static triage, not a guarantee; `route`/`drc` results
   are ground truth.
3. **Decide on external layout rework.** This is the caller's decision; the
   agent workflow never edits layouts or moves parts.
   - `blocked` (hard gate failed): do not route. Report the hard-gate reasons
     and ask for a fixed input/layout, then re-run layout feedback. `review`
     returns `fix_layout` for layout/physical failures or `inspect_input` for
     input/netlist integrity failures.
   - `unlikely`/`recommended` (or `possible`/`consider`): tell the caller the
     estimated completion probability and that improving the input layout
     externally is recommended or worth considering. If the caller can edit
     the layout externally, have them do so and re-run layout feedback before
     routing; otherwise continue with the reviewed plan and report the actual
     route outcome. A high static-risk score does not guarantee a partial
     result: the 0.4.0 `0496` benchmark completes 83/83 with clean DRC. Do not
     recommend internal placement search, schematic changes or text-to-PCB.
   - `likely`/`none`: no layout rework is indicated; continue.
4. **Review.** Call `review` and follow its decision:
   - `route_now`: route with the recommended safe defaults.
   - `route_with_tuning`: pass `route_plan.recommended_options` to `route`
     unchanged and reuse the same design input. Keep the recommended budget;
     if the requested budget is below the recommendation, either raise it or
     expect a partial result. High static risk still returns
     `route_with_tuning` even when `layout_score` recommends external layout
     improvement (`0496` is the reference case); the decision is static, so the
     route can still complete (the 0.4.0 `0496` benchmark does).
   - `inspect_input`: stop routing, report the input/netlist/integrity
     problems and actions, and ask for a corrected input.
   - `fix_layout`: stop routing, report the outline/pad/fixed-input physical
     problems and actions, and ask for a corrected design.
   Do not treat any decision as permission to move parts or run internal
   placement search. `review` never recommends placement, schematics or
   text-to-PCB.
5. **Route.** Call `route` with the reviewed options and explicit paths (or a
   bounded `rurouting-job/1` `job_config` file). A route is successful only
   when `status` is `completed`, `routing.unrouted` is empty and
   `drc.violations` is empty. Fixed-input via DFM findings in
   `drc.fixed_input_violations` do not block success under the default
   `via_dfm_fixed_copper: "warn"` policy. Always report `partial`, `stopped`,
   `cancelled`, unrouted connections and DRC counts explicitly. Read
   `pin_escape` and `routing.unreachable_connections`: connections whose
   source or target pin has no passable cell on the returned grid cannot be
   started by more time at that configuration; when they remain after the
   configured refinement and pad-escape neckdown, report them as
   layout/footprint/class-rule problems instead of rerunning. A preflight
   profile may list them at the planned grid before fallback stages run.
   For ordinary fine-pitch or pad-escape limits, prefer the router's local
   controlled escape rule (`pad_escape_width_um`) over external placement.
   Only `placement_fixable` findings between two different components are
   placement candidates; same-footprint findings, same-component class-floor
   findings and board-edge findings are not.
   Check `drc.new_copper_violations` and
   `drc.fixed_input_clearance_violations` separately: routing with no new
   copper violations can still leave fixed-input DRC for the layout owner.
   Verification is on by default (`verify_ses: auto`): the tool re-reads the
   serialized SES, reloads the design, reruns exact DRC and compares it with
   the in-memory route, and `success` requires verification to pass. Pass
   `verify_ses: false` (or `"never"`) only to skip it deliberately;
   `verify_ses: true`/`"always"` forces it even without route outputs, and
   `ses_verification_output` writes the report. For long runs,
   use `job_submit` with the same options (and `artifacts: true` for an
   artifact job), poll `job_status`, and control it with `job_stop` or
   `job_cancel`.
6. **Confirm.** Call `drc` only when a standalone clearance check is needed;
   `drc` does not route. To verify an already emitted SES independently, pass
   `ses` (path) or `ses_text` (inline): the DRC fields then describe the design
   plus SES copper and `ses_verification` reports structural, placement,
   fixed/routed-copper and DRC checks without an in-memory route comparison.
7. **Summarize and deliver.** Call `review` again with `route_result` and/or
   `drc_result` to get `route_summary`/`drc_summary`. Report the outcome and
   hand back SES, DRC, profile and review artifacts from explicit paths; for a
   job, read `job_status.result` and fetch files with `job_artifacts` and
   `job_artifact`.
   If `route_summary.assessment` is `clean`, report the clean outcome and do
   not reroute solely because high static risk keeps `decision` at
   `route_with_tuning`; M0 keeps static-risk precedence and exposes the
   outcome in `route_summary`; the limitation is recorded in issue #62 and no
   reroute-suppression change is currently planned.

Do not start overlapping route calls for the same board. If routing twice
with identical inputs, say so; identical runs are deterministic. Hosted
`/layout-feedback` is synchronous and separate from `/jobs`; it never queues a
route job or consumes route admission.

## High fine-pitch / escape risk (0496-style)

For boards such as `0496_kitspace_f-91w` with a fine-pitch QFN and dense
fanout, expect high fine-pitch/escape and local-density risk. At the default
900000 ms budget, `layout_score` reports 27% completion probability
(`probability` 0.273, `unlikely`, `estimated_route_ms` about 244575 ms or about
245 s) with `optimization.priority: recommended` and external
layout-improvement guidance. Use `route_with_tuning` guidance with fanout,
escape, refinement and repair emphasis; do not spend budget on extra passes
before fanout/escape and repair. Do not recommend or enable internal placement
search, global placement or schematic changes; external layout rework is the
caller's decision. The guidance does not change default policy rules or
guarantee completion; report unrouted connections and DRC findings as they
are. On `0496` the static score remains 27% while the 0.4.0 default benchmark
routes 83/83 with clean DRC, so treat the score as triage rather than a verdict.

## Budgets, stop and cancellation

- `time_budget_ms` has two uses. On route jobs it bounds execution. On
  `layout_profile`, `/layout-feedback`, `review` and `inspect.layout` it sets
  the layout-score horizon (default 900000); the layout-feedback budget never
  starts or stops route execution, and `inspect` always uses the default.
- Set `time_budget_ms` on long routes. `review`'s
  `route_plan.budget.recommended_time_budget_ms` vs
  `requested_time_budget_ms` shows the recommendation; server default/max
  caps and clamps appear in `diagnostics`. `memory_budget_mb` is a soft
  admission/preflight budget, not an OS limit.
- If a route ends `partial` with `stop_reason: "time_budget"`, report the
  partial snapshot; raise the budget at most once if the caller agrees and the
  recommendation calls for it.
- Use MCP `job_submit` + `job_status` for long runs (non-MCP HTTP clients can
  use route-only `/jobs`). `job_stop` (or `POST /jobs/<id>/stop`) requests a
  graceful stop: the best snapshot is retained, DRC runs, configured outputs
  are written, and the job finishes `partial` with `stop_reason: "user_stop"`.
- `job_cancel` (or `POST /jobs/<id>/cancel`, or stdio
  `notifications/cancelled` for a synchronous route) is hard cancellation: it
  retains the best snapshot in the result but writes no DRC or output files.
  Hard cancel wins over graceful stop, which wins over the time-budget
  deadline. Repeating stop/cancel on a terminal job is a no-op.
- The CLI has no graceful-stop signal; `SIGINT` terminates it. Prefer checkpoints
  (`checkpoint_on_best`, `checkpoint_output`) for long runs when graceful stop
  is unavailable.

## Explicit artifacts

- Omitted output paths write nothing. Use explicit paths:
  - `route`: `output` (SES), `drc_output`, `manifest_output`; optional
    `ses_verification_output` (verification is on by default; pass
    `verify_ses: false` to disable it).
  - `layout_profile`: `output`, `manifest_output`.
  - `review`: `output`, `profile_output`, `manifest_output`.
  - `drc`: `output`, `manifest_output`.
  - `inspect`: writes nothing.
  - `POST /layout-feedback`: accepts no output paths and writes nothing.
- Keep all paths in one call distinct. The tools reject conflicting
  `output`/`profile_output`/`manifest_output` paths before writing. Read `wrote`
  and `manifest.artifacts` to see what was written; primary outputs and the
  manifest are named in `wrote`, supporting files are listed in
  `manifest.artifacts` with sizes and digests.
- Hosted route artifact jobs (`job_submit` with `"artifacts": true`) require
  server `artifact_dir`. Send inline `design_text` only; server path and
  output fields are rejected. Use `job_artifacts` to list
  (`route.ses`, `route.drc.json`, `manifest.json`) and `job_artifact` to read
  UTF-8 text content; the HTTP `GET /jobs/<id>/artifacts[/<name>]` endpoints
  remain for non-MCP clients and binary artifacts. `/jobs` accepts `route`
  only; `layout_profile` and `review` are not job tools and have no job
  artifacts. Artifact files persist until the operator removes them.
- Never claim a file exists unless `wrote` reports it or the artifact endpoint
  returned it.

## Reporting

Include in the final report:

- the board/input name and `input.content_digest`; `run_id` from the manifest;
- the `layout_score` at the chosen budget: percent/`probability`, `band`,
  `optimization.priority`/message, and the external layout decision (rework
  considered/performed externally, or proceed as-is);
- profile risk tier and key `reason_codes`, plus the `review` decision and
  summary;
- the exact route outcome: `status`, `stop_reason`, connections/routed/
  unrouted, reachable/unreachable connections, DRC `violations`,
  `fixed_input_violations`, `new_copper_violations` and
  `fixed_input_clearance_violations` (plus the same-footprint/placement-fixable
  split and net-class attribution when present), the pin-escape unreachable
  count (and `pad_escape` preview when a pad-escape width was configured), and
  whether `via_dfm_checked` was true;
- artifact paths, artifact names/content used, or URLs with manifest digests;
- any limitation that affects the claim: the profile and `layout_score` are
  static advisory estimates, not a routability guarantee or infeasibility
  certificate; router DRC is not manufacturing sign-off; default angle/via
  rules and fixed copper were respected; the agent workflow did not move parts;
  and no internal placement or schematic work was done.

Do not promise clean routing or completion, do not report a partial run as
complete, and do not hide unrouted connections, DRC findings, skipped checks
or missing artifacts.
