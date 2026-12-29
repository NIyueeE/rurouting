#!/usr/bin/env python3
"""Run rurouting over one PCBWorld-Bench split and score it.

The harness is deliberately generic over the prepared dataset roots:

* D2: `--dataset d2 --boards-root .../synth_2L_v2/test --dsn-root .../synth_2L_v2_dsn/test`
* D3 : `--dataset pcbench --boards-root .../pcbench/exacad_sorted --dsn-root .../pcbench/exacad_sorted_dsn`
* D3-C: `--dataset d3c` uses the same PCBench layout with the fixed 10-board
  `hard.test` subset listed in `d3c_boards.txt`; a separate boards/dsn root is
  required so the runner discovers exactly those ten boards

Each board is routed with the released rurouting defaults, the SES is converted
with PCBWorld's own `ses_to_kicadpcb.py`, and the result is scored by the
equivalent rubric in this directory.

Placement-search validation (`--placement`) adds the router's placement flags
and records their report metrics:

* `--placement_report <out>/placements/<board>.json`
* `--adjusted_dsn <out>/adjusted/<board>.dsn`
* `--adjusted_pcb <out>/adjusted/<board>.kicad_pcb`

When the adjusted `.kicad_pcb` is produced it becomes the base board for SES
conversion and for `score_board` (the project file is copied alongside it), so
SES coordinates and scoring match the adjusted placement. If the router does
not produce it (search disabled or failed), the original board is used. The
report's `moved_components`, `max_displacement_um`, `trials`,
`accepted_trials` and `fallback_to_baseline` values are appended to every row
and aggregated in `summary.json`. `--router-arg` supplies additional router
arguments for tuning (repeat the flag once per argument).

Example (from the repository root):

    uv run --python /usr/bin/python3 --with pyyaml \
        bench/pcbworld/run.py --dataset pcbench \
        --pcbworld-root reference/pcbworld \
        --boards-root reference/pcbworld_data/pcbench/exacad_sorted \
        --dsn-root reference/pcbworld_data/pcbench/exacad_sorted_dsn \
        --out reference/pcbworld_data/rurouting_results_d3a_final \
        --split-name d3a

    # Placement-search validation on a D* split:
    uv run --python /usr/bin/python3 --with pyyaml \
        bench/pcbworld/run.py --dataset pcbench \
        --pcbworld-root reference/pcbworld \
        --boards-root reference/pcbworld_data_d_star/d3a/boards \
        --dsn-root reference/pcbworld_data_d_star/d3a/dsn \
        --out reference/pcbworld_data_d_star/rurouting_results_d3a_placement \
        --split-name d3a --placement \
        --router-arg=--router.placement.max_candidates --router-arg=8
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

from score import load_reward_config, score_board

D3C_BOARDS = Path(__file__).with_name("d3c_boards.txt")


@dataclass(frozen=True)
class Board:
    board_id: str
    bare_pcb: Path
    project: Path
    dsn: Path


@dataclass
class Row:
    board: str
    status: str
    exit_code: int | None
    route: str
    seconds: float
    success: bool
    clean_pass: bool
    routability: float
    final_potential: float
    initial_potential: float
    potential_gain: float
    unconnected: int
    drc_errors: int
    wirelength_mm: float
    via_count: int
    track_count: int
    error: str = ""
    moved_components: int = 0
    max_displacement_um: float = 0.0
    trials: int = 0
    accepted_trials: int = 0
    fallback_to_baseline: bool = False


def discover(args: argparse.Namespace) -> list[Board]:
    if args.dataset == "d2":
        boards = []
        for pcb in sorted(args.boards_root.glob("board_*.kicad_pcb")):
            board_id = pcb.stem
            boards.append(
                Board(
                    board_id=board_id,
                    bare_pcb=pcb,
                    project=pcb.with_suffix(".kicad_pro"),
                    dsn=args.dsn_root / f"{board_id}_unrouted.dsn",
                )
            )
        return boards

    boards = []
    for directory in sorted(p for p in args.boards_root.iterdir() if p.is_dir()):
        boards.append(
            Board(
                board_id=directory.name,
                bare_pcb=directory / "processed_v9_guide_v3_unrouted.kicad_pcb",
                project=directory / "processed_v9_guide_v3.kicad_pro",
                dsn=args.dsn_root
                / directory.name
                / "processed_v9_guide_v3_unrouted.dsn",
            )
        )
    return boards


def parse_route(stdout: str) -> str:
    for line in stdout.splitlines():
        if line.startswith("routing: "):
            return line.removeprefix("routing: ").split(" connections", 1)[0]
    return ""


def _count_list(value: Any) -> int:
    """Return an array length (or an integer count) for a report field."""

    if isinstance(value, (list, tuple)):
        return len(value)
    if isinstance(value, int) and not isinstance(value, bool):
        return value
    return 0


def read_placement_metrics(path: Path) -> tuple[dict[str, Any], str | None]:
    """Read placement metrics from a router report.

    Returns the normalized metrics and an optional warning string. Missing
    fields fall back to the zero/False defaults so reports without a search
    (or older reports) do not break the harness.
    """

    metrics: dict[str, Any] = {
        "moved_components": 0,
        "max_displacement_um": 0.0,
        "trials": 0,
        "accepted_trials": 0,
        "fallback_to_baseline": False,
    }
    if not path.is_file():
        return metrics, None
    try:
        report = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return metrics, f"cannot read placement report {path}: {exc}"
    if not isinstance(report, dict):
        return metrics, f"placement report {path} is not a JSON object"
    metrics["moved_components"] = _count_list(report.get("moved_components"))
    metrics["trials"] = _count_list(report.get("trials"))
    displacement = report.get("max_displacement_um", 0.0)
    if isinstance(displacement, (int, float)) and not isinstance(displacement, bool):
        metrics["max_displacement_um"] = float(displacement)
    accepted = report.get("accepted_trials", 0)
    if isinstance(accepted, (int, float)) and not isinstance(accepted, bool):
        metrics["accepted_trials"] = int(accepted)
    fallback = report.get("fallback_to_baseline", False)
    metrics["fallback_to_baseline"] = fallback if isinstance(fallback, bool) else False
    return metrics, None


def apply_placement_metrics(row: Row, metrics: dict[str, Any]) -> None:
    """Copy normalized placement metrics onto a result row."""

    row.moved_components = int(metrics["moved_components"])
    row.max_displacement_um = float(metrics["max_displacement_um"])
    row.trials = int(metrics["trials"])
    row.accepted_trials = int(metrics["accepted_trials"])
    row.fallback_to_baseline = bool(metrics["fallback_to_baseline"])


def _mean(values: Any) -> float:
    items = list(values)
    return sum(items) / len(items) if items else 0.0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dataset",
        choices=("d2", "pcbench", "d3c"),
        required=True,
        help="d2 (synthetic), pcbench (all D3 folders under the roots) or d3c (same layout, 10-board hard.test subset)",
    )
    parser.add_argument("--pcbworld-root", type=Path, required=True)
    parser.add_argument("--boards-root", type=Path, required=True)
    parser.add_argument("--dsn-root", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--split-name", default="")
    parser.add_argument("--target", type=Path, default=Path("target/release/rurouting"))
    parser.add_argument(
        "--reward-config",
        type=Path,
        default=None,
        help="default: experiments/kdd/configs/reward/drc_dense_promoted.yaml (paper Table 3)",
    )
    parser.add_argument("--skip-route", action="store_true")
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument(
        "--placement",
        action="store_true",
        help=(
            "enable router placement search and pass --placement_report, "
            "--adjusted_dsn and --adjusted_pcb under the output directory"
        ),
    )
    parser.add_argument(
        "--router-arg",
        action="append",
        default=[],
        metavar="VALUE",
        help=(
            "extra router CLI argument (repeatable; e.g. "
            "--router-arg=--router.placement.max_candidates --router-arg=8)"
        ),
    )
    args = parser.parse_args()

    out = args.out.resolve()
    (out / "ses").mkdir(parents=True, exist_ok=True)
    (out / "routed").mkdir(parents=True, exist_ok=True)
    (out / "logs").mkdir(parents=True, exist_ok=True)
    if args.placement:
        (out / "placements").mkdir(parents=True, exist_ok=True)
        (out / "adjusted").mkdir(parents=True, exist_ok=True)

    reward_path = args.reward_config or (
        args.pcbworld_root
        / "experiments"
        / "kdd"
        / "configs"
        / "reward"
        / "drc_dense_promoted.yaml"
    )
    reward = load_reward_config(reward_path)

    sys.path.insert(0, str(args.pcbworld_root.resolve()))
    from methods.baselines.rule_based._converters.ses_to_kicadpcb import convert

    boards = discover(args)
    if args.dataset == "d3c":
        expected = {
            line.strip()
            for line in D3C_BOARDS.read_text(encoding="utf-8").splitlines()
            if line.strip()
        }
        found = {board.board_id for board in boards}
        if found != expected:
            print(
                "d3c boards root mismatch: "
                f"missing={sorted(expected - found)} extra={sorted(found - expected)}",
                file=sys.stderr,
            )
            return 2
    if args.limit:
        boards = boards[: args.limit]
    if not boards:
        print("no boards found", file=sys.stderr)
        return 2
    previous: dict[str, dict[str, Any]] = {}
    if args.skip_route and (out / "results.json").is_file():
        previous = {
            item["board"]: item
            for item in json.loads((out / "results.json").read_text(encoding="utf-8"))
        }

    rows: list[Row] = []
    for index, board in enumerate(boards, 1):
        ses = out / "ses" / f"{board.board_id}.ses"
        routed = out / "routed" / f"{board.board_id}.kicad_pcb"
        routed_project = routed.with_suffix(".kicad_pro")
        log_path = out / "logs" / f"{board.board_id}.log"
        placement_report = out / "placements" / f"{board.board_id}.json"
        adjusted_dsn = out / "adjusted" / f"{board.board_id}.dsn"
        adjusted_pcb = out / "adjusted" / f"{board.board_id}.kicad_pcb"
        adjusted_project = adjusted_pcb.with_suffix(".kicad_pro")
        row = Row(
            board=board.board_id,
            status="not_run",
            exit_code=None,
            route="",
            seconds=0.0,
            success=False,
            clean_pass=False,
            routability=0.0,
            final_potential=0.0,
            initial_potential=0.0,
            potential_gain=0.0,
            unconnected=0,
            drc_errors=0,
            wirelength_mm=0.0,
            via_count=0,
            track_count=0,
        )
        if args.skip_route and board.board_id in previous:
            prior = previous[board.board_id]
            row.exit_code = prior.get("exit_code")
            row.route = str(prior.get("route", ""))
            row.seconds = float(prior.get("seconds", 0.0))
            apply_placement_metrics(
                row,
                {
                    "moved_components": prior.get("moved_components", 0),
                    "max_displacement_um": prior.get("max_displacement_um", 0.0),
                    "trials": prior.get("trials", 0),
                    "accepted_trials": prior.get("accepted_trials", 0),
                    "fallback_to_baseline": prior.get("fallback_to_baseline", False),
                },
            )
        try:
            for required in (board.bare_pcb, board.project, board.dsn):
                if not required.is_file():
                    raise FileNotFoundError(required)

            if not args.skip_route:
                if args.placement:
                    # Never mix stale placement outputs from an earlier run
                    # with the outputs of this router invocation.
                    for stale in (
                        placement_report,
                        adjusted_dsn,
                        adjusted_pcb,
                        adjusted_project,
                    ):
                        stale.unlink(missing_ok=True)
                started = time.monotonic()
                command = [
                    str(args.target),
                    "-de",
                    f"{board.dsn}+{board.project}+{board.bare_pcb}",
                    "-do",
                    str(ses),
                ]
                if args.placement:
                    command.extend(
                        [
                            "--router.placement.enabled",
                            "true",
                            "--placement_report",
                            str(placement_report),
                            "--adjusted_dsn",
                            str(adjusted_dsn),
                            "--adjusted_pcb",
                            str(adjusted_pcb),
                        ]
                    )
                command.extend(args.router_arg)
                process = subprocess.run(
                    command,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                row.seconds = round(time.monotonic() - started, 3)
                row.exit_code = process.returncode
                row.route = parse_route(process.stdout)
                log_path.write_text(
                    process.stdout + "\n[stderr]\n" + process.stderr, encoding="utf-8"
                )
            if not ses.is_file():
                raise RuntimeError("router produced no SES")

            # Reuse placement outputs written by the router (or left by an
            # earlier placement run under --skip-route); without them keep the
            # original board as the SES/scoring base.
            use_placement = (args.placement or args.skip_route) and adjusted_pcb.is_file()
            if use_placement:
                shutil.copy2(board.project, adjusted_project)
                base_pcb = adjusted_pcb
                base_project = adjusted_project
            else:
                base_pcb = board.bare_pcb
                base_project = board.project
            if args.placement or args.skip_route:
                if placement_report.is_file():
                    metrics, warning = read_placement_metrics(placement_report)
                    if warning:
                        print(f"warning: {board.board_id}: {warning}", file=sys.stderr)
                    apply_placement_metrics(row, metrics)
                elif args.placement and not args.skip_route:
                    print(
                        f"warning: {board.board_id}: placement report missing: "
                        f"{placement_report}",
                        file=sys.stderr,
                    )

            stats = convert(ses, base_pcb, routed)
            if stats.get("unmapped_nets"):
                raise RuntimeError(f"unmapped nets: {stats['unmapped_nets']}")
            shutil.copy2(base_project, routed_project)

            scored = score_board(
                routed,
                base_pcb,
                reward,
                routed_project=routed_project,
                bare_project=base_project,
            )
            row.status = "ok"
            row.success = scored["success"]
            row.clean_pass = scored["clean_pass"]
            row.routability = scored["routability"]
            row.final_potential = scored["final_potential"]
            row.initial_potential = scored["initial_potential"]
            row.potential_gain = scored["potential_gain"]
            row.unconnected = scored["unconnected"]
            row.drc_errors = scored["drc_errors_only_count"]
            row.wirelength_mm = scored["wirelength_mm"]
            row.via_count = scored["via_count"]
            row.track_count = scored["track_count"]
        except Exception as exc:  # noqa: BLE001 - the row records the failure
            row.status = "error"
            row.error = f"{type(exc).__name__}: {exc}"

        rows.append(row)
        out.joinpath("results.json").write_text(
            json.dumps([asdict(item) for item in rows], indent=2), encoding="utf-8"
        )
        with out.joinpath("results.tsv").open("w", encoding="utf-8") as handle:
            fields = list(Row.__dataclass_fields__)
            handle.write("\t".join(fields) + "\n")
            for item in rows:
                handle.write("\t".join(str(getattr(item, field)) for field in fields) + "\n")
        placement_suffix = ""
        if (
            row.moved_components
            or row.trials
            or row.accepted_trials
            or row.max_displacement_um
            or row.fallback_to_baseline
        ):
            placement_suffix = (
                f" moved={row.moved_components} max={row.max_displacement_um:.1f}um "
                f"trials={row.trials} accepted={row.accepted_trials} "
                f"fallback={row.fallback_to_baseline}"
            )
        print(
            f"{index:>3}/{len(boards)} {board.board_id} {row.status} "
            f"route={row.route or '-'} cp={row.clean_pass} "
            f"pot={row.potential_gain:.3f} time={row.seconds:.3f}s"
            f"{placement_suffix}",
            flush=True,
        )

    ok = [row for row in rows if row.status == "ok"]
    clean = sum(1 for row in rows if row.clean_pass)
    summary = {
        "split": args.split_name or args.dataset,
        "boards": len(rows),
        "clean_pass": clean,
        "clean_pass_rate": clean / len(rows) if rows else 0.0,
        "mean_routability": (
            sum(row.routability for row in ok) / len(ok) if ok else 0.0
        ),
        "mean_potential_gain": (
            sum(row.potential_gain for row in ok) / len(ok) if ok else 0.0
        ),
        "mean_final_potential": (
            sum(row.final_potential for row in ok) / len(ok) if ok else 0.0
        ),
        "mean_wirelength_mm": (
            sum(row.wirelength_mm for row in ok) / len(ok) if ok else 0.0
        ),
        "mean_vias": sum(row.via_count for row in ok) / len(ok) if ok else 0.0,
        "mean_seconds": sum(row.seconds for row in ok) / len(ok) if ok else 0.0,
        "drc_errors": sum(row.drc_errors for row in rows),
        "unconnected": sum(row.unconnected for row in rows),
        "status_counts": {
            status: sum(1 for row in rows if row.status == status)
            for status in sorted({row.status for row in rows})
        },
        "mean_moved_components": _mean(row.moved_components for row in ok),
        "total_moved_components": sum(row.moved_components for row in rows),
        "mean_max_displacement_um": _mean(
            row.max_displacement_um for row in ok
        ),
        "max_displacement_um": max(
            (row.max_displacement_um for row in rows), default=0.0
        ),
        "mean_trials": _mean(row.trials for row in ok),
        "total_trials": sum(row.trials for row in rows),
        "mean_accepted_trials": _mean(row.accepted_trials for row in ok),
        "total_accepted_trials": sum(row.accepted_trials for row in rows),
        "mean_fallback_to_baseline": _mean(
            1.0 if row.fallback_to_baseline else 0.0 for row in ok
        ),
        "total_fallback_to_baseline": sum(
            1 for row in rows if row.fallback_to_baseline
        ),
    }
    out.joinpath("summary.json").write_text(
        json.dumps(summary, indent=2), encoding="utf-8"
    )
    print(json.dumps(summary, indent=2))
    return 0 if clean == len(rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
