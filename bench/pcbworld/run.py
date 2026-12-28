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

Example (from the repository root):

    uv run --python /usr/bin/python3 --with pyyaml \
        bench/pcbworld/run.py --dataset pcbench \
        --pcbworld-root reference/pcbworld \
        --boards-root reference/pcbworld_data/pcbench/exacad_sorted \
        --dsn-root reference/pcbworld_data/pcbench/exacad_sorted_dsn \
        --out reference/pcbworld_data/rurouting_results_d3a_final \
        --split-name d3a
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
    args = parser.parse_args()

    out = args.out.resolve()
    (out / "ses").mkdir(parents=True, exist_ok=True)
    (out / "routed").mkdir(parents=True, exist_ok=True)
    (out / "logs").mkdir(parents=True, exist_ok=True)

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
        try:
            for required in (board.bare_pcb, board.project, board.dsn):
                if not required.is_file():
                    raise FileNotFoundError(required)

            if not args.skip_route:
                started = time.monotonic()
                process = subprocess.run(
                    [
                        str(args.target),
                        "-de",
                        f"{board.dsn}+{board.project}+{board.bare_pcb}",
                        "-do",
                        str(ses),
                    ],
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

            stats = convert(ses, board.bare_pcb, routed)
            if stats.get("unmapped_nets"):
                raise RuntimeError(f"unmapped nets: {stats['unmapped_nets']}")
            shutil.copy2(board.project, routed_project)

            scored = score_board(
                routed,
                board.bare_pcb,
                reward,
                routed_project=routed_project,
                bare_project=board.project,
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
        print(
            f"{index:>3}/{len(boards)} {board.board_id} {row.status} "
            f"route={row.route or '-'} cp={row.clean_pass} "
            f"pot={row.potential_gain:.3f} time={row.seconds:.3f}s",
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
    }
    out.joinpath("summary.json").write_text(
        json.dumps(summary, indent=2), encoding="utf-8"
    )
    print(json.dumps(summary, indent=2))
    return 0 if clean == len(rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
