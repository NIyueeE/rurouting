#!/usr/bin/env python3
"""Remove duplicate Edge.Cuts primitives from one KiCad board.

Stock KiCad 9.0.2 rejects three of the PCBench D3-A boards with
`invalid_outline` because their `Edge.Cuts` layer contains the same segment
twice.  Removing the exact duplicates yields the same physical outline and
lets the official preprocessing chain accept all 99 D3-A boards.

Run one board per process (KiCad's Python bindings are not reliable when
loading/saving several boards in one interpreter):

    uv run --python /usr/bin/python3 bench/pcbworld/dedupe_outline.py \\
        input.kicad_pcb --output output.kicad_pcb
"""

from __future__ import annotations

import argparse
from pathlib import Path

import pcbnew


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("board", type=Path)
    parser.add_argument(
        "--output",
        type=Path,
        help="write here instead of overwriting the input board",
    )
    args = parser.parse_args()

    board = pcbnew.LoadBoard(str(args.board))
    seen: set[tuple[object, ...]] = set()
    removed = 0
    for drawing in list(board.GetDrawings()):
        if drawing.GetLayer() != pcbnew.Edge_Cuts:
            continue
        # PCB_TARGET and other markers can sit on Edge.Cuts without exposing
        # shape endpoints; they are not outline primitives to deduplicate.
        if not hasattr(drawing, "GetStart") or not hasattr(drawing, "GetEnd"):
            continue
        start = drawing.GetStart()
        end = drawing.GetEnd()
        center = drawing.GetCenter()
        key = (
            type(drawing).__name__,
            str(drawing.GetShape()),
            start.x,
            start.y,
            end.x,
            end.y,
            center.x,
            center.y,
            drawing.GetWidth(),
        )
        reverse = (key[0], key[1], key[4], key[5], key[2], key[3], *key[6:])
        if key in seen or reverse in seen:
            board.Remove(drawing)
            removed += 1
        else:
            seen.add(key)

    output = args.output or args.board
    pcbnew.SaveBoard(str(output), board)
    print(f"{args.board}: removed {removed} duplicate Edge.Cuts primitive(s) -> {output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
