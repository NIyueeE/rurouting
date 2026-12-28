#!/usr/bin/env python3
"""PCBWorld-Bench metrics with the official reward formula and stock KiCad DRC.

The scoring kernel in the PCBWorld repository is a Python wrapper around a
private GPL Engine build.  This module reproduces the *same* rubric locally
without building that Engine:

* KiCad's own `kicad-cli pcb drc` supplies the DRC and ratsnest records.
* The `potential` section of the selected reward YAML (`drc_dense_promoted`
  by default, or `configs/reward/pcbworld_reward.yaml` via
  `--reward-config`) is loaded verbatim, and the reward terms are evaluated
  in the same order as `pcb_world.core.reward.PotentialReward`.
* KiCad's `unconnected_items` list is the ratsnest MST edge count, so a net's
  pad-group count is one plus its open-edge count; the local `routability` and
  `success` formulas therefore match the official pad-group metric.
* Pad connectivity, board bbox, track length and via count come from KiCad's
  Python API, which is also what the official scorer ultimately reads.

Run it with the system interpreter that can import `pcbnew` (KiCad 9):

    uv run --python /usr/bin/python3 --with pyyaml \
        bench/pcbworld/score.py --routed ROUTED.kicad_pcb \
        --bare BARE.kicad_pcb --project PROJECT.kicad_pro \
        --reward-config path/to/pcbworld_reward.yaml

This is an independent implementation: no PCBWorld Engine code is linked or
loaded.  It is intended for benchmark reporting and regression checks, not as a
runtime dependency of the router.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import math
import os
import re
import shutil
import subprocess
import tempfile
from collections import Counter, defaultdict
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pcbnew
import yaml

PROMOTED_DRC_TYPES = frozenset({"track_dangling", "via_dangling", "net_conflict"})
SEVERITY_ERROR = "error"
SEVERITY_WARNING = "warning"
ORPHAN_NET = "<orphan>"


@dataclass(frozen=True)
class BoardInfo:
    """Board properties the reward reads through the KiCad Python API."""

    bbox_w: float
    bbox_h: float
    board_net_count: int
    target_net_count: int
    all_pad_net_names: frozenset[str]
    routable_net_names: frozenset[str]
    wirelength_mm: float
    track_count: int
    via_count: int


def _to_mm(board_units: int) -> float:
    """Convert KiCad's internal nanometres to millimetres."""

    return board_units / 1_000_000.0


def board_info(pcb: Path) -> BoardInfo:
    """Read the board facts used by the PCBWorld reward and metrics."""

    with _quiet_native_stderr():
        board = pcbnew.LoadBoard(str(pcb))
        bbox = board.GetBoardEdgesBoundingBox()
        width = _to_mm(bbox.GetWidth())
        height = _to_mm(bbox.GetHeight())
        if width <= 0 or height <= 0:
            bbox = board.ComputeBoundingBox()
            width = _to_mm(bbox.GetWidth())
            height = _to_mm(bbox.GetHeight())

        all_pad_nets: set[int] = set()
        routable_pad_counts: Counter[int] = Counter()
        net_names: dict[int, str] = {}
        for footprint in board.GetFootprints():
            for pad in footprint.Pads():
                net_code = int(pad.GetNetCode())
                if net_code <= 0:
                    continue
                all_pad_nets.add(net_code)
                net_names[net_code] = pad.GetNetname()
                if pad.GetAttribute() != pcbnew.PAD_ATTRIB_NPTH:
                    routable_pad_counts[net_code] += 1

        routable_names = frozenset(
            net_names[net_code]
            for net_code, count in routable_pad_counts.items()
            if count >= 2
        )

        tracks = list(board.GetTracks())
        vias = [track for track in tracks if isinstance(track, pcbnew.PCB_VIA)]
        segments = [track for track in tracks if not isinstance(track, pcbnew.PCB_VIA)]
        wirelength_mm = sum(int(track.GetLength()) for track in segments) / 1_000_000.0

        return BoardInfo(
            bbox_w=width,
            bbox_h=height,
            board_net_count=max(int(board.GetNetCount()), 1),
            target_net_count=len(all_pad_nets),
            all_pad_net_names=frozenset(net_names.values()),
            routable_net_names=routable_names,
            wirelength_mm=wirelength_mm,
            track_count=len(segments),
            via_count=len(vias),
        )


@contextlib.contextmanager
def _quiet_native_stderr():
    """Temporarily silence KiCad's per-load wxWidgets debug chatter.

    ``pcbnew.LoadBoard`` prints one line per image format handler on every
    call.  Only the native file descriptor is redirected, and it is restored
    before exceptions propagate, so real errors still reach the caller.
    """

    saved = os.dup(2)
    devnull = os.open(os.devnull, os.O_WRONLY)
    try:
        os.dup2(devnull, 2)
        yield
    finally:
        os.dup2(saved, 2)
        os.close(devnull)
        os.close(saved)


def _run_drc(pcb: Path, project: Path | None) -> dict[str, Any]:
    """Run the stock KiCad DRC against the project's design rules.

    A temporary board+project pair is used when the project filename does not
    match the board stem: KiCad resolves a board's project by stem, while the
    benchmark materials carry separate guide/unrouted names.
    """

    with tempfile.TemporaryDirectory(prefix="rurouting-drc-") as temp:
        temp_dir = Path(temp)
        staged_pcb = temp_dir / "board.kicad_pcb"
        shutil.copy2(pcb, staged_pcb)
        if project is not None:
            shutil.copy2(project, temp_dir / "board.kicad_pro")
        output = temp_dir / "drc.json"
        process = subprocess.run(
            [
                "kicad-cli",
                "pcb",
                "drc",
                "--format",
                "json",
                "--severity-all",
                "--output",
                str(output),
                str(staged_pcb),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if process.returncode != 0 or not output.is_file():
            raise RuntimeError(
                "kicad-cli DRC failed for "
                f"{pcb} (exit {process.returncode}): {process.stderr[-500:]}"
            )
        return json.loads(output.read_text(encoding="utf-8"))


def _item_nets(record: dict[str, Any]) -> tuple[str, ...]:
    """Net names carried by one DRC record, deduplicated in encounter order."""

    found: list[str] = []
    for item in record.get("items", []):
        for net_name in re.findall(r"\[([^\]]+)\]", item.get("description", "")):
            if net_name not in found:
                found.append(net_name)
    return tuple(found)


def _all_violations(drc: dict[str, Any]) -> list[dict[str, Any]]:
    """Combine DRC violations and the separate unconnected-items list.

    KiCad reports missing connections in their own JSON list, but the official
    Engine exposes them inside the DRC violation list as error-severity
    "Missing connection between items" records.  The reward counts them in both
    the unconnected term and the DRC term.
    """

    records: list[dict[str, Any]] = []
    for violation in drc.get("violations", []):
        records.append(
            {
                "type": str(violation.get("type", "")),
                "severity": str(violation.get("severity", "")),
                "description": str(violation.get("description", "")),
                "nets": _item_nets(violation),
            }
        )
    for violation in drc.get("unconnected_items", []):
        records.append(
            {
                "type": "unconnected_items",
                "severity": str(violation.get("severity", SEVERITY_ERROR)),
                "description": str(violation.get("description", "")),
                "nets": _item_nets(violation),
            }
        )
    return records


def _record_is_error(record: dict[str, Any]) -> bool:
    return record["severity"] == SEVERITY_ERROR


def _record_is_promoted(record: dict[str, Any]) -> bool:
    return _record_is_error(record) or record["type"] in PROMOTED_DRC_TYPES


def _record_is_error_or_warning(record: dict[str, Any]) -> bool:
    return record["severity"] in (SEVERITY_ERROR, SEVERITY_WARNING)


def _counts(records: list[dict[str, Any]], predicate: Any) -> tuple[int, dict[str, int]]:
    """Count matching records and attribute each one to every net it touches."""

    total = 0
    per_net: dict[str, int] = defaultdict(int)
    for record in records:
        if not predicate(record):
            continue
        total += 1
        nets = record["nets"]
        if not nets:
            per_net[ORPHAN_NET] += 1
        else:
            for net_name in nets:
                per_net[net_name] += 1
    return total, dict(per_net)


def _drc_penalty(
    per_net: dict[str, int], violation_count: int, config: dict[str, Any]
) -> float:
    shape = str(config.get("drc_shape", "linear"))
    if shape == "linear":
        return float(config.get("drc_penalty", 0.5)) * violation_count
    if shape == "log_per_net":
        offset = float(config.get("drc_log_offset", 2.0))
        penalty = 0.0
        distinct_nets = len(per_net)
        aggregate_scale = float(config.get("drc_log_agg_scale", 0.0))
        if aggregate_scale > 0 and distinct_nets > 0:
            penalty += aggregate_scale * math.log1p(distinct_nets / offset)
        log_scale = float(config.get("drc_log_scale", 1.0))
        for violations in per_net.values():
            if violations > 0:
                penalty += log_scale * math.log1p(violations / offset)
        return penalty
    if shape == "saturating":
        offset = float(config.get("drc_saturation_offset", 2.0))
        distinct_nets = len(per_net)
        aggregate_scale = float(config.get("drc_aggregate_scale", 5.0))
        per_net_scale = float(config.get("drc_per_net_scale", 1.0))
        penalty = (
            aggregate_scale * distinct_nets / (distinct_nets + offset)
            if distinct_nets > 0
            else 0.0
        )
        for violations in per_net.values():
            if violations > 0:
                penalty += per_net_scale * violations / (violations + offset)
        return penalty
    raise ValueError(f"unsupported drc_shape: {shape!r}")


def _select_severity(
    errors: tuple[int, dict[str, int]],
    promoted: tuple[int, dict[str, int]],
    warnings: tuple[int, dict[str, int]],
    mode: str,
) -> tuple[int, dict[str, int]]:
    if mode == "errors_only":
        return errors
    if mode == "errors_and_promoted":
        return promoted
    if mode == "errors_and_warnings":
        return warnings
    raise ValueError(f"unsupported drc_severity_mode: {mode!r}")


def _potential_terms(
    config: dict[str, Any],
    info: BoardInfo,
    pad_group_sum: int,
    state: dict[str, Any],
) -> dict[str, float]:
    """Evaluate PotentialReward.potential(state) from the YAML weights."""

    completion_bonus = float(config.get("completion_bonus", 5.0))
    if config.get("completion_bonus_log_scale") is not None:
        completion_bonus = float(config["completion_bonus_log_scale"]) * math.log1p(
            info.board_net_count
        )
    elif config.get("completion_bonus_padgroup_scale") is not None:
        completion_bonus = (
            float(config["completion_bonus_padgroup_scale"]) * pad_group_sum
        )

    clean_completion_bonus = float(config.get("clean_completion_bonus", 0.0))
    if config.get("clean_completion_bonus_log_scale") is not None:
        clean_completion_bonus = float(
            config["clean_completion_bonus_log_scale"]
        ) * math.log1p(info.board_net_count)
    elif config.get("clean_completion_bonus_padgroup_scale") is not None:
        clean_completion_bonus = (
            float(config["clean_completion_bonus_padgroup_scale"]) * pad_group_sum
        )

    wirelength_penalty = float(config.get("wirelength_penalty", 0.0))
    if config.get("wirelength_bbox_normalize", False):
        long_edge = max(info.bbox_w, info.bbox_h)
        if long_edge <= 0:
            raise ValueError("wirelength_bbox_normalize needs a positive board bbox")
        wirelength_penalty /= long_edge

    net_completion_bonus = float(config.get("net_completion_bonus", 0.0))
    net_clean_bonus = float(config.get("net_clean_bonus", 0.0))
    unconnected_penalty = float(config.get("unconnected_penalty", 1.0))
    via_penalty = float(config.get("via_penalty", 0.0))

    if config.get("net_bonus_size_log_scale", 0.0) or config.get(
        "net_bonus_size_linear_scale", 0.0
    ):
        raise NotImplementedError("size-weighted net bonus is not part of pcbworld_reward")

    per_net = state["per_net"]
    dirty_nets = sum(
        1 for name, count in per_net.items() if count > 0 and name != ORPHAN_NET
    )
    drc_penalty_magnitude = _drc_penalty(per_net, state["drc_count"], config)
    pending = float(state["unconnected"])
    unconnected_term = -unconnected_penalty * pending
    completion = completion_bonus if pending == 0 else 0.0
    net_completion = net_completion_bonus * float(state["connected_net_count"])
    net_clean = net_clean_bonus * float(info.target_net_count - dirty_nets)
    clean_completion = clean_completion_bonus if state["drc_count"] == 0 else 0.0
    wirelength = -wirelength_penalty * float(state["wirelength_mm"])
    vias = -via_penalty * float(state["via_count"])
    total = (
        unconnected_term
        + completion
        - drc_penalty_magnitude
        + net_completion
        + net_clean
        + clean_completion
        + wirelength
        + vias
    )
    return {
        "unconnected_penalty": unconnected_term,
        "completion_bonus": completion,
        "drc_penalty": -drc_penalty_magnitude,
        "net_completion_bonus": net_completion,
        "net_clean_bonus": net_clean,
        "clean_completion_bonus": clean_completion,
        "wirelength_penalty": wirelength,
        "via_penalty": vias,
        "total": total,
    }


def _state_from_board(
    info: BoardInfo,
    info_mode: str,
    unconnected: int,
    unconnected_by_net: dict[str, int],
    counts_by_mode: dict[str, tuple[int, dict[str, int]]],
    wirelength_mm: float,
    via_count: int,
) -> dict[str, Any]:
    drc_count, per_net = counts_by_mode[info_mode]
    return {
        "unconnected": unconnected,
        "connected_net_count": max(0, info.target_net_count - len(unconnected_by_net)),
        "drc_count": drc_count,
        "per_net": per_net,
        "wirelength_mm": wirelength_mm,
        "via_count": via_count,
    }


def _score_from(
    routed_pcb: Path,
    bare_pcb: Path,
    routed_project: Path | None,
    bare_project: Path | None,
    reward_config: dict[str, Any],
    keep_drc: bool = False,
) -> dict[str, Any]:
    routed_info = board_info(routed_pcb)
    bare_info = board_info(bare_pcb)
    routed_drc = _run_drc(routed_pcb, routed_project)
    bare_drc = _run_drc(bare_pcb, bare_project)

    routed_records = _all_violations(routed_drc)
    bare_records = _all_violations(bare_drc)
    severity_mode = str(reward_config.get("drc_severity_mode", "errors_only"))

    def by_mode(records: list[dict[str, Any]]) -> dict[str, tuple[int, dict[str, int]]]:
        return {
            "errors_only": _counts(records, _record_is_error),
            "errors_and_promoted": _counts(records, _record_is_promoted),
            "errors_and_warnings": _counts(records, _record_is_error_or_warning),
        }

    routed_modes = by_mode(routed_records)
    bare_modes = by_mode(bare_records)

    def unconnected_records(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
        return [record for record in records if record["type"] == "unconnected_items"]

    routed_unconnected_records = unconnected_records(routed_records)
    bare_unconnected_records = unconnected_records(bare_records)
    routed_unconnected = len(routed_unconnected_records)
    bare_unconnected = len(bare_unconnected_records)

    def unconnected_by_net(records: list[dict[str, Any]]) -> dict[str, int]:
        result: dict[str, int] = defaultdict(int)
        for record in records:
            for net_name in record["nets"]:
                result[net_name] += 1
        return dict(result)

    routed_unconnected_by_net = unconnected_by_net(routed_unconnected_records)
    bare_unconnected_by_net = unconnected_by_net(bare_unconnected_records)

    # KiCad's unconnected_items list is the ratsnest MST edge count, one per
    # missing connection: pad_groups(net) == 1 + open_edges(net) for every net
    # that has pads.  The official initial pad-group total sums that value over
    # all pad nets, including single-pad nets (not only routable nets).
    pad_group_sum = len(bare_info.all_pad_net_names) + sum(
        count
        for net_name, count in bare_unconnected_by_net.items()
        if net_name in bare_info.all_pad_net_names
    )

    selected_mode = severity_mode
    routed_state = _state_from_board(
        routed_info,
        selected_mode,
        routed_unconnected,
        routed_unconnected_by_net,
        routed_modes,
        routed_info.wirelength_mm,
        routed_info.via_count,
    )
    bare_state = _state_from_board(
        bare_info,
        selected_mode,
        bare_unconnected,
        bare_unconnected_by_net,
        bare_modes,
        0.0,
        0,
    )
    final_potential = _potential_terms(
        reward_config, bare_info, pad_group_sum, routed_state
    )
    initial_potential = _potential_terms(
        reward_config, bare_info, pad_group_sum, bare_state
    )

    required = bare_unconnected
    routability = (
        1.0
        if required == 0
        else max(0.0, min(1.0, (required - routed_unconnected) / required))
    )
    success = routed_unconnected == 0
    errors_only_count, _ = routed_modes["errors_only"]
    promoted_count, _ = routed_modes["errors_and_promoted"]
    result: dict[str, Any] = {
        "success": success,
        "clean_pass": bool(success and errors_only_count == 0),
        "routability": routability,
        "unconnected": routed_unconnected,
        "bare_unconnected": bare_unconnected,
        "drc_errors_only_count": errors_only_count,
        "drc_errors_and_promoted_count": promoted_count,
        "track_count": routed_info.track_count,
        "via_count": routed_info.via_count,
        "wirelength_mm": routed_info.wirelength_mm,
        "final_potential": final_potential["total"],
        "initial_potential": initial_potential["total"],
        "potential_gain": final_potential["total"] - initial_potential["total"],
        "phi_components": final_potential,
        "initial_phi_components": initial_potential,
        "pad_group_sum": pad_group_sum,
        "target_net_count": bare_info.target_net_count,
        "routable_net_count": len(bare_info.routable_net_names),
        "severity_mode": selected_mode,
        "bbox_mm": [routed_info.bbox_w, routed_info.bbox_h],
    }
    if keep_drc:
        result["routed_drc"] = routed_drc
        result["bare_drc"] = bare_drc
    return result


def score_board(
    routed_pcb: Path,
    bare_pcb: Path,
    reward_config: dict[str, Any],
    *,
    routed_project: Path | None = None,
    bare_project: Path | None = None,
) -> dict[str, Any]:
    """Score one routed board against the corresponding bare board."""

    return _score_from(
        routed_pcb,
        bare_pcb,
        routed_project,
        bare_project,
        reward_config,
        keep_drc=False,
    )


def load_reward_config(path: Path) -> dict[str, Any]:
    """Load the potential dictionary from a PCBWorld reward YAML."""

    document = yaml.safe_load(path.read_text(encoding="utf-8"))
    potential = document.get("potential") if isinstance(document, dict) else None
    if not isinstance(potential, dict):
        raise ValueError(f"{path} has no 'potential' mapping")
    return potential


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--routed", type=Path, required=True)
    parser.add_argument("--bare", type=Path, required=True)
    parser.add_argument("--routed-project", type=Path)
    parser.add_argument("--bare-project", type=Path)
    parser.add_argument("--reward-config", type=Path, required=True)
    parser.add_argument("--keep-drc", action="store_true")
    args = parser.parse_args()

    config = load_reward_config(args.reward_config)
    result = _score_from(
        args.routed,
        args.bare,
        args.routed_project,
        args.bare_project,
        config,
        keep_drc=args.keep_drc,
    )
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
