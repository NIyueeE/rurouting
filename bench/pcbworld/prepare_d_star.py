#!/usr/bin/env python3
"""Prepare the D* placement-search benchmark splits from the base PCBWorld data.

The placement-search validation needs copies of the D2, D3-A, D3-B and D3-C
splits in which the key mechanical/interface components are locked in place,
so the router can move only the components that are actually free to move.
This script copies the base splits and marks those fixed components in the
DSN and in every project ``.kicad_pcb`` copy, preserving every other byte.

Sources (relative to the repository root)::

    d2  = reference/pcbworld_data/synthetic/synth_2L_v2/test
          reference/pcbworld_data/synthetic/synth_2L_v2_dsn/test
    d3a = reference/pcbworld_data/pcbench/exacad_sorted
          reference/pcbworld_data/pcbench/exacad_sorted_dsn
    d3b = reference/pcbworld_data_d3b/pcbench/exacad_sorted
          reference/pcbworld_data_d3b/pcbench/exacad_sorted_dsn
    d3c = reference/pcbworld_data_d3c/pcbench/exacad_sorted
          reference/pcbworld_data_d3c/pcbench/exacad_sorted_dsn

Output (``reference/pcbworld_data_d_star`` by default, git-ignored)::

    <out>/<split>/boards/...    board files in the layout run.py expects
    <out>/<split>/dsn/...       matching DSN files (+ .orp / project copies)
    <out>/manifests/<split>.json   per-split manifest
    <out>/manifests/summary.json   counts for every generated split

Fixed-component rules
---------------------

A component is fixed when **any** of these rules matches:

1. Its DSN ``(place ...)`` entry already carries ``(lock_type position)``.
2. Its matching KiCad footprint already carries ``(locked yes)``.
3. D3-A/B/C only: its reference prefix (the leading ASCII letters of the
   reference, upper-cased) is one of::

       J P JP CON CN USB HDMI SW TP H MH REF FID

4. D3-A/B/C only: its footprint image name (``library:footprint``) contains
   an interface/mechanical/module keyword.  Matching is case-insensitive over
   tokens produced by splitting on punctuation and camel-case boundaries;
   tokens also match a small plural suffix or a longer word starting with the
   keyword (>= 4 letters).  The keyword list is::

       mounting hole, hole, screwhole, fiducial, logo, connector, header,
       socket strip, usb, rj45, rj12, microSD, card, barrel, jack, molex,
       terminal block, wire pad, SolderWirePad, Connect:1pin, castellated pad,
       IDC, SMA, Pogo, PicoBlade, KK-6410, Amphenol, screw terminal, testpoint,
       measurement point, button, switch, tactile, LCD, display, OLED,
       rf module, ESP32-WROOM, ESP-12, PHOTON, antenna, shield, Arduino, FONA,
       NRF24, Adafruit module.

   A few documented matching refinements keep the keyword test from locking
   clearly movable parts or missing common spellings:

   * ``hole`` matches a ``hole``/``holes`` token unless it is the second word
     of ``through hole`` / ``thru hole`` (so through-hole resistors and
     capacitors stay movable); it also matches ``MountingHole`` / ``M2.5_HOLE``.
   * ``header`` also matches the ``PINHEAD`` spelling (``Connect:PINHEAD1-2``).
   * ``testpoint`` also matches a standalone ``TP`` boundary, e.g.
     ``kicad-footprints:SMD_TP0.8mm`` and ``TP_1mm`` (but not ``TPS730``).
   * ``SMA`` does not match the diode package names ``D_SMA*`` /
     ``Diode-SMA*``; those are diodes, not SMA connectors.
   * ``NRF24`` also matches the camel-cased ``nRF24`` spelling.

5. D3-A/B/C only: the DSN library image has at least ``--large-part-pins``
   pins (default 40).  The pin count is the number of ``(pin ...)`` entries
   in the ``(image <name> ...)`` block of the DSN.

D2 is synthetic and every footprint is a single ``SamplePad:*`` pad with a
``P<net>_<index>`` reference, so the D3 prefix rule cannot be used (``P``
would match every part) and there are no mechanical/interface footprints.
Instead, D2* uses a deterministic anchor rule (``--d2-anchors per-net``,
the default): for every DSN net, the component owning the lexicographically
smallest pin token ``<ref>-<pin>`` is fixed, so each net keeps one stable
endpoint and whole-board drift is bounded without locking the whole board.
Pass ``--d2-anchors none`` to build a no-fixed D2 variant instead.

Locks are applied as follows, byte-for-byte otherwise unchanged:

* DSN: append `` (lock_type position)`` before the closing parenthesis of the
  fixed component's ``(place ...)`` entry (the router parser accepts the
  attribute after ``(PN ...)``).
* KiCad PCB: insert a ``(locked yes)`` child line after the matching
  ``(footprint "<name>"`` header in every ``.kicad_pcb`` file of that board's
  copied project directory and in the matching copied DSN directory.  If a
  footprint already has ``(locked no)``, its value is changed to ``yes``
  instead of adding a duplicate attribute.

The DSN scanner understands the Specctra ``(string_quote ")`` declaration and
quoted tokens; the KiCad scanner understands quoted strings with backslash
escapes.  All edits are pure insertions (or the rare ``locked no`` value
replacement), and every generated file is re-parsed to verify the lock state.

Usage (from the repository root)::

    python3 bench/pcbworld/prepare_d_star.py
    python3 bench/pcbworld/prepare_d_star.py --d2-anchors none
    python3 bench/pcbworld/prepare_d_star.py --large-part-pins 32 --force

The script refuses to overwrite an existing split output unless ``--force``
is given; ``--splits d2,d3a`` regenerates only the named splits.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

SCHEMA_VERSION = 1

# ---------------------------------------------------------------------------
# Fixed-component heuristic
# ---------------------------------------------------------------------------

FIXED_REF_PREFIXES: tuple[str, ...] = (
    "J",
    "P",
    "JP",
    "CON",
    "CN",
    "USB",
    "HDMI",
    "SW",
    "TP",
    "H",
    "MH",
    "REF",
    "FID",
)

# Ordered keyword rules.  Each label maps to token phrases; matching is done
# over normalized tokens (see normalize_tokens).  The order is the reason
# reported first when several keywords match the same footprint.
KEYWORD_PHRASES: dict[str, tuple[tuple[str, ...], ...]] = {
    "mounting hole": (("mounting", "hole"),),
    "hole": (("hole",),),
    "screwhole": (("screwhole",),),
    "fiducial": (("fiducial",),),
    "logo": (("logo",),),
    "connector": (("connector",),),
    "header": (("header",), ("pinhead",)),
    "socket strip": (("socket", "strip"),),
    "usb": (("usb",),),
    "rj45": (("rj45",),),
    "rj12": (("rj12",),),
    "microSD": (("micro", "sd"), ("microsd",)),
    "card": (("card",),),
    "barrel": (("barrel",),),
    "jack": (("jack",),),
    "molex": (("molex",),),
    "terminal block": (("terminal", "block"),),
    "wire pad": (("wire", "pad"), ("wirepad",)),
    "SolderWirePad": (("solder", "wire", "pad"), ("solderwirepad",)),
    "Connect:1pin": (("connect", "1pin"), ("connect1pin",)),
    "castellated pad": (("castellated", "pad"),),
    "IDC": (("idc",),),
    "SMA": (("sma",),),
    "Pogo": (("pogo",),),
    "PicoBlade": (("pico", "blade"), ("picoblade",)),
    "KK-6410": (("kk", "6410"), ("kk6410",)),
    "Amphenol": (("amphenol",),),
    "screw terminal": (("screw", "terminal"), ("screwterminal",)),
    "testpoint": (("testpoint",), ("test", "point"), ("tp",)),
    "measurement point": (("measurement", "point"),),
    "button": (("button",),),
    "switch": (("switch",),),
    "tactile": (("tactile",),),
    "LCD": (("lcd",),),
    "display": (("display",),),
    "OLED": (("oled",),),
    "rf module": (("rf", "module"),),
    "ESP32-WROOM": (("esp32", "wroom"), ("esp32wroom",)),
    "ESP-12": (("esp", "12"), ("esp12",)),
    "PHOTON": (("photon",),),
    "antenna": (("antenna",),),
    "shield": (("shield",),),
    "Arduino": (("arduino",),),
    "FONA": (("fona",),),
    "NRF24": (("nrf24",), ("n", "rf24")),
    "Adafruit module": (("adafruit",),),
}

_TP_ALIAS = re.compile(r"(?<![a-z])tp(?![a-z])")
_LEADING_LETTERS = re.compile(r"[A-Za-z]+")


def normalize_tokens(image: str) -> list[str]:
    """Split a footprint image name into lowercase matching tokens.

    Boundaries are inserted between an acronym and a following lowercase word
    (``USBcablecracker`` -> ``USB cablecracker``) and between a lowercase or
    digit and an uppercase letter (``MountingHole`` -> ``Mounting Hole``,
    ``ESP-12E`` -> ``ESP-12 E``), then punctuation separates tokens.
    """

    text = re.sub(r"([A-Z]{2,})(?=[a-z])", r"\1 ", image)
    text = re.sub(r"([a-z0-9])(?=[A-Z])", r"\1 ", text)
    text = re.sub(r"[^A-Za-z0-9]+", " ", text).lower()
    return text.split()


def _token_matches(tok: str, word: str) -> bool:
    if tok == word or tok == f"{word}s" or tok == f"{word}es":
        return True
    return len(word) >= 4 and tok.startswith(word)


def _phrase_matches(tokens: list[str], index: int, phrase: tuple[str, ...]) -> bool:
    if index + len(phrase) > len(tokens):
        return False
    return all(
        _token_matches(tokens[index + offset], word)
        for offset, word in enumerate(phrase)
    )


def keyword_match(image: str) -> str | None:
    """Return the first keyword rule label matching ``image``, else ``None``."""

    tokens = normalize_tokens(image)
    for label, phrases in KEYWORD_PHRASES.items():
        for phrase in phrases:
            for index in range(len(tokens)):
                if not _phrase_matches(tokens, index, phrase):
                    continue
                if label == "hole" and index > 0 and tokens[index - 1] in (
                    "through",
                    "thru",
                ):
                    continue
                if label == "SMA" and ("diode" in tokens or "diodes" in tokens):
                    continue
                return label
        if label == "testpoint" and _TP_ALIAS.search(image.lower()):
            return label
    return None


def reference_prefix(reference: str) -> str:
    """Return the leading ASCII letters of a reference, upper-cased."""

    match = _LEADING_LETTERS.match(reference)
    return match.group(0).upper() if match else ""


# ---------------------------------------------------------------------------
# Byte-exact S-expression scanning
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Token:
    kind: str  # "atom", "quoted" or "list"
    start: int
    end: int


def detect_dsn_quote(data: bytes) -> int:
    """Return the Specctra ``string_quote`` character declared by ``data``."""

    index = data.find(b"string_quote")
    if index < 0:
        return 0x22
    rest = data[index + len(b"string_quote") :].lstrip(b" \t\r\n")
    if rest and rest[0] in (0x22, 0x27):
        return rest[0]
    return 0x22


def _skip_string_quote_form(data: bytes, start: int) -> int | None:
    """Skip a Specctra ``(string_quote X)`` form whose value is a raw char.

    The declaration itself contains the quote character unpaired, so treating
    it as a normal quoted token would swallow the rest of the file.  Returns
    the index just after the closing parenthesis, or ``None`` when ``start``
    does not begin such a form.
    """

    if data[start] != 0x28:
        return None
    index = start + 1
    while index < len(data) and data[index] in b" \t\r\n":
        index += 1
    if not data.startswith(b"string_quote", index):
        return None
    index += len(b"string_quote")
    if index >= len(data) or data[index] not in b" \t\r\n":
        return None
    while index < len(data) and data[index] in b" \t\r\n":
        index += 1
    if index >= len(data) or data[index] in b"()":
        return None
    index += 1  # the quote character itself, unquoted in Specctra
    while index < len(data) and data[index] != 0x29:
        if data[index] not in b" \t\r\n":
            return None
        index += 1
    if index >= len(data):
        return None
    return index + 1


def scan_form(data: bytes, start: int, quote: int) -> int:
    """Return the exclusive end offset of the form starting at ``start``."""

    if data[start] != 0x28:
        raise ValueError(f"expected '(' at byte {start}")
    depth = 0
    index = start
    length = len(data)
    while index < length:
        byte = data[index]
        if byte == 0x28:
            skipped = _skip_string_quote_form(data, index)
            if skipped is not None:
                index = skipped
                continue
            depth += 1
            index += 1
        elif byte == 0x29:
            depth -= 1
            index += 1
            if depth == 0:
                return index
        elif byte == quote:
            index += 1
            while index < length:
                if data[index] == 0x5C:  # backslash escape
                    index += 2
                    continue
                if data[index] == quote:
                    index += 1
                    break
                index += 1
            else:
                raise ValueError(f"unterminated quoted token at byte {start}")
        else:
            index += 1
    raise ValueError(f"unbalanced S-expression starting at byte {start}")


def form_children(
    data: bytes, start: int, end: int, quote: int
) -> list[Token]:
    """Return the direct children of the form ``data[start:end]``."""

    children: list[Token] = []
    index = start + 1
    limit = end - 1  # closing parenthesis
    while index < limit:
        byte = data[index]
        if byte in b" \t\r\n":
            index += 1
            continue
        if byte == 0x28:
            child_end = scan_form(data, index, quote)
            children.append(Token("list", index, child_end))
            index = child_end
            continue
        if byte == quote:
            token_end = index + 1
            while token_end < limit:
                if data[token_end] == 0x5C:
                    token_end += 2
                    continue
                if data[token_end] == quote:
                    token_end += 1
                    break
                token_end += 1
            children.append(Token("quoted", index, token_end))
            index = token_end
            continue
        token_end = index
        while token_end < limit and data[token_end] not in b" \t\r\n()":
            token_end += 1
        children.append(Token("atom", index, token_end))
        index = token_end
    return children


def decode_token(data: bytes, token: Token) -> str:
    """Decode an atom or quoted token to text (escape-aware)."""

    raw = data[token.start : token.end]
    if token.kind == "quoted":
        inner = raw[1:-1]
        if b"\\" in inner:
            out = bytearray()
            index = 0
            while index < len(inner):
                if inner[index] == 0x5C and index + 1 < len(inner):
                    nxt = inner[index + 1]
                    if nxt in (0x22, 0x5C):
                        out.append(nxt)
                        index += 2
                        continue
                out.append(inner[index])
                index += 1
            return out.decode("utf-8", "replace")
        return inner.decode("utf-8", "replace")
    return raw.decode("utf-8", "replace")


def root_form(data: bytes, quote: int, expected_heads: set[str]) -> tuple[int, int]:
    """Find the first top-level form whose head is in ``expected_heads``."""

    index = 0
    length = len(data)
    while index < length:
        if data[index] == 0x28:
            end = scan_form(data, index, quote)
            children = form_children(data, index, end, quote)
            if children and children[0].kind != "list":
                if decode_token(data, children[0]) in expected_heads:
                    return index, end
            index = end
            continue
        index += 1
    raise ValueError(f"no {'/'.join(sorted(expected_heads))} form found")


def apply_edits(data: bytes, edits: Iterable[tuple[int, int, bytes]]) -> bytes:
    """Apply non-overlapping ``(start, end, replacement)`` byte edits."""

    ordered = sorted(edits, key=lambda edit: (edit[0], edit[1]))
    output = bytearray()
    cursor = 0
    for start, end, replacement in ordered:
        if start < cursor or end > len(data) or start > end:
            raise ValueError(
                f"invalid/overlapping edit ({start}, {end}) at cursor {cursor}"
            )
        output += data[cursor:start]
        output += replacement
        cursor = end
    output += data[cursor:]
    return bytes(output)


# ---------------------------------------------------------------------------
# DSN parsing
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class DsnPlace:
    reference: str
    image: str
    start: int
    end: int
    locked: bool


@dataclass
class DsnInfo:
    places: dict[str, DsnPlace]
    image_pins: dict[str, int]
    nets: list[tuple[str, list[str]]]


def parse_dsn(data: bytes) -> DsnInfo:
    """Parse placements, library image pin counts and nets from a DSN file."""

    quote = detect_dsn_quote(data)
    root_start, root_end = root_form(data, quote, {"pcb"})
    places: dict[str, DsnPlace] = {}
    image_pins: dict[str, int] = {}
    nets: list[tuple[str, list[str]]] = []

    for root_child in form_children(data, root_start, root_end, quote):
        if root_child.kind != "list":
            continue
        kids = form_children(data, root_child.start, root_child.end, quote)
        if not kids or kids[0].kind == "list":
            continue
        head = decode_token(data, kids[0])
        if head == "placement":
            for component in kids[1:]:
                if component.kind != "list":
                    continue
                component_children = form_children(
                    data, component.start, component.end, quote
                )
                if not component_children or component_children[0].kind == "list":
                    continue
                if decode_token(data, component_children[0]) != "component":
                    continue
                if len(component_children) < 2:
                    continue
                image = decode_token(data, component_children[1])
                for place in component_children[2:]:
                    if place.kind != "list":
                        continue
                    place_children = form_children(data, place.start, place.end, quote)
                    if not place_children or place_children[0].kind == "list":
                        continue
                    if decode_token(data, place_children[0]) != "place":
                        continue
                    if len(place_children) < 2:
                        raise ValueError("DSN (place ...) entry has no reference")
                    reference = decode_token(data, place_children[1])
                    if reference in places:
                        raise ValueError(f"duplicate DSN placement reference {reference!r}")
                    locked = False
                    for attribute in place_children[2:]:
                        if attribute.kind != "list":
                            continue
                        attribute_children = form_children(
                            data, attribute.start, attribute.end, quote
                        )
                        if (
                            attribute_children
                            and attribute_children[0].kind != "list"
                            and decode_token(data, attribute_children[0]) == "lock_type"
                            and any(
                                child.kind != "list"
                                and decode_token(data, child) == "position"
                                for child in attribute_children[1:]
                            )
                        ):
                            locked = True
                    places[reference] = DsnPlace(
                        reference=reference,
                        image=image,
                        start=place.start,
                        end=place.end,
                        locked=locked,
                    )
        elif head == "library":
            for image in kids[1:]:
                if image.kind != "list":
                    continue
                image_children = form_children(data, image.start, image.end, quote)
                if not image_children or image_children[0].kind == "list":
                    continue
                if decode_token(data, image_children[0]) != "image":
                    continue
                if len(image_children) < 2:
                    continue
                name = decode_token(data, image_children[1])
                pins = 0
                for item in image_children[2:]:
                    if item.kind != "list":
                        continue
                    item_children = form_children(data, item.start, item.end, quote)
                    if (
                        item_children
                        and item_children[0].kind != "list"
                        and decode_token(data, item_children[0]) == "pin"
                    ):
                        pins += 1
                image_pins[name] = pins
        elif head == "network":
            for net in kids[1:]:
                if net.kind != "list":
                    continue
                net_children = form_children(data, net.start, net.end, quote)
                if not net_children or net_children[0].kind == "list":
                    continue
                if decode_token(data, net_children[0]) != "net":
                    continue
                if len(net_children) < 2:
                    continue
                name = decode_token(data, net_children[1])
                pins: list[str] = []
                for item in net_children[2:]:
                    if item.kind != "list":
                        continue
                    item_children = form_children(data, item.start, item.end, quote)
                    if (
                        item_children
                        and item_children[0].kind != "list"
                        and decode_token(data, item_children[0]) == "pins"
                    ):
                        pins.extend(
                            decode_token(data, child)
                            for child in item_children[1:]
                            if child.kind != "list"
                        )
                nets.append((name, pins))
    return DsnInfo(places=places, image_pins=image_pins, nets=nets)


# ---------------------------------------------------------------------------
# KiCad PCB parsing
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class PcbFootprint:
    reference: str
    name: str
    start: int
    end: int
    name_end: int
    locked: bool
    locked_value_span: Token | None


def parse_pcb(data: bytes) -> dict[str, PcbFootprint]:
    """Parse footprints (reference, name, lock state, spans) from a KiCad PCB."""

    quote = 0x22
    root_start, root_end = root_form(data, quote, {"kicad_pcb"})
    footprints: dict[str, PcbFootprint] = {}
    for child in form_children(data, root_start, root_end, quote):
        if child.kind != "list":
            continue
        kids = form_children(data, child.start, child.end, quote)
        if not kids or kids[0].kind == "list":
            continue
        if decode_token(data, kids[0]) not in ("footprint", "module"):
            continue
        if len(kids) < 2:
            continue
        name_token = kids[1]
        name = decode_token(data, name_token)
        reference: str | None = None
        locked = False
        locked_value_span: Token | None = None
        for field in kids[2:]:
            if field.kind != "list":
                continue
            field_children = form_children(data, field.start, field.end, quote)
            if not field_children or field_children[0].kind == "list":
                continue
            field_head = decode_token(data, field_children[0])
            if field_head == "locked":
                if len(field_children) >= 2 and field_children[1].kind != "list":
                    value = decode_token(data, field_children[1])
                    if value in ("no", "false", "0"):
                        locked = False
                        locked_value_span = field_children[1]
                    else:
                        locked = True
                        locked_value_span = None
                else:
                    locked = True
                    locked_value_span = None
            elif field_head == "property":
                if (
                    len(field_children) >= 3
                    and field_children[1].kind != "list"
                    and field_children[2].kind != "list"
                    and decode_token(data, field_children[1]) == "Reference"
                ):
                    reference = decode_token(data, field_children[2])
            elif field_head == "fp_text" and reference is None:
                if (
                    len(field_children) >= 3
                    and field_children[1].kind != "list"
                    and field_children[2].kind != "list"
                    and decode_token(data, field_children[1]) == "reference"
                ):
                    reference = decode_token(data, field_children[2])
        if reference is None:
            raise ValueError(f"footprint {name!r} has no Reference property")
        if reference in footprints:
            raise ValueError(f"duplicate footprint reference {reference!r}")
        footprints[reference] = PcbFootprint(
            reference=reference,
            name=name,
            start=child.start,
            end=child.end,
            name_end=name_token.end,
            locked=locked,
            locked_value_span=locked_value_span,
        )
    return footprints


def _locked_child_insertion(data: bytes, footprint: PcbFootprint) -> tuple[int, bytes]:
    """Return the insertion offset/text for a ``(locked yes)`` child line."""

    newline = data.find(b"\n", footprint.name_end, footprint.end)
    if newline != -1:
        line_start = newline + 1
        cursor = line_start
        while cursor < footprint.end and data[cursor] in (0x20, 0x09):
            cursor += 1
        indent = data[line_start:cursor] or b"\t\t"
        return line_start, indent + b"(locked yes)\n"
    return footprint.name_end, b"\n\t\t(locked yes)"


def _pcb_lock_edit(
    data: bytes, footprint: PcbFootprint
) -> tuple[int, int, bytes] | None:
    """Return the edit that locks ``footprint``, or ``None`` if it is locked."""

    if footprint.locked:
        return None
    if footprint.locked_value_span is not None:
        token = footprint.locked_value_span
        return token.start, token.end, b"yes"
    position, insertion = _locked_child_insertion(data, footprint)
    return position, position, insertion


# ---------------------------------------------------------------------------
# Dataset layout
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class SplitSpec:
    name: str
    label: str
    layout: str  # "d2" (flat) or "pcbench" (per-board directories)
    boards_root: str
    dsn_root: str
    uses_d3_heuristic: bool


SPLIT_SPECS: dict[str, SplitSpec] = {
    "d2": SplitSpec(
        name="d2",
        label="D2",
        layout="d2",
        boards_root="reference/pcbworld_data/synthetic/synth_2L_v2/test",
        dsn_root="reference/pcbworld_data/synthetic/synth_2L_v2_dsn/test",
        uses_d3_heuristic=False,
    ),
    "d3a": SplitSpec(
        name="d3a",
        label="D3-A",
        layout="pcbench",
        boards_root="reference/pcbworld_data/pcbench/exacad_sorted",
        dsn_root="reference/pcbworld_data/pcbench/exacad_sorted_dsn",
        uses_d3_heuristic=True,
    ),
    "d3b": SplitSpec(
        name="d3b",
        label="D3-B",
        layout="pcbench",
        boards_root="reference/pcbworld_data_d3b/pcbench/exacad_sorted",
        dsn_root="reference/pcbworld_data_d3b/pcbench/exacad_sorted_dsn",
        uses_d3_heuristic=True,
    ),
    "d3c": SplitSpec(
        name="d3c",
        label="D3-C",
        layout="pcbench",
        boards_root="reference/pcbworld_data_d3c/pcbench/exacad_sorted",
        dsn_root="reference/pcbworld_data_d3c/pcbench/exacad_sorted_dsn",
        uses_d3_heuristic=True,
    ),
}

D3_PCB_NAME = "processed_v9_guide_v3_unrouted.kicad_pcb"
D3_PROJECT_NAME = "processed_v9_guide_v3.kicad_pro"
D3_DSN_NAME = "processed_v9_guide_v3_unrouted.dsn"

D2_DSN_NAME = "{board_id}_unrouted.dsn"
D2_PROJECT_NAME = "{board_id}.kicad_pro"


@dataclass
class BoardSource:
    board_id: str
    board_dir: Path | None
    dsn_dir: Path | None
    board_files: list[Path]
    dsn_files: list[Path]
    dsn_file: Path
    pcb_file: Path
    project_file: Path


def discover_boards(spec: SplitSpec, repo_root: Path, d3c_ids: set[str]) -> list[BoardSource]:
    """Return the board sources for one split."""

    boards_root = repo_root / spec.boards_root
    dsn_root = repo_root / spec.dsn_root
    for required in (boards_root, dsn_root):
        if not required.is_dir():
            raise FileNotFoundError(f"{spec.label} source directory is missing: {required}")

    boards: list[BoardSource] = []
    if spec.layout == "d2":
        for pcb in sorted(boards_root.glob("board_*.kicad_pcb")):
            board_id = pcb.stem
            dsn = dsn_root / D2_DSN_NAME.format(board_id=board_id)
            project = boards_root / D2_PROJECT_NAME.format(board_id=board_id)
            board_files = [
                path
                for path in (
                    pcb,
                    project,
                    pcb.with_suffix(".kicad_prl"),
                )
                if path.is_file()
            ]
            dsn_files = [
                path
                for path in (dsn, dsn_root / f"{board_id}.orp")
                if path.is_file()
            ]
            boards.append(
                BoardSource(
                    board_id=board_id,
                    board_dir=None,
                    dsn_dir=None,
                    board_files=board_files,
                    dsn_files=dsn_files,
                    dsn_file=dsn,
                    pcb_file=pcb,
                    project_file=project,
                )
            )
    else:
        for directory in sorted(p for p in boards_root.iterdir() if p.is_dir()):
            board_id = directory.name
            dsn_dir = dsn_root / board_id
            board_files = sorted(p for p in directory.iterdir() if p.is_file())
            dsn_files = (
                sorted(p for p in dsn_dir.iterdir() if p.is_file())
                if dsn_dir.is_dir()
                else []
            )
            dsn = dsn_dir / D3_DSN_NAME
            pcb = directory / D3_PCB_NAME
            project = directory / D3_PROJECT_NAME
            boards.append(
                BoardSource(
                    board_id=board_id,
                    board_dir=directory,
                    dsn_dir=dsn_dir,
                    board_files=board_files,
                    dsn_files=dsn_files,
                    dsn_file=dsn,
                    pcb_file=pcb,
                    project_file=project,
                )
            )
        if spec.name == "d3c" and d3c_ids:
            found = {board.board_id for board in boards}
            if found != d3c_ids:
                missing = sorted(d3c_ids - found)
                extra = sorted(found - d3c_ids)
                raise ValueError(
                    "D3-C source boards differ from bench/pcbworld/d3c_boards.txt: "
                    f"missing={missing} extra={extra}"
                )
    if not boards:
        raise ValueError(f"no boards found for {spec.label} under {boards_root}")
    for board in boards:
        for required in (board.dsn_file, board.pcb_file, board.project_file):
            if not required.is_file():
                raise FileNotFoundError(f"{spec.label} {board.board_id}: missing {required}")
    return boards


def _copy_file(source: Path, destination: Path) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, destination)


# ---------------------------------------------------------------------------
# Analysis and patching
# ---------------------------------------------------------------------------


@dataclass
class FixedComponent:
    reference: str
    image: str
    reasons: list[str]

    def manifest_entry(self) -> dict[str, object]:
        return {
            "ref": self.reference,
            "image": self.image,
            "reasons": self.reasons,
        }


def _anchor_references(info: DsnInfo) -> dict[str, list[str]]:
    """D2 anchor rule: one fixed component per net (first pin token)."""

    anchors: dict[str, list[str]] = {}
    for net_name, pins in info.nets:
        if not pins:
            continue
        first_pin = sorted(pins)[0]
        if "-" not in first_pin:
            raise ValueError(
                f"net {net_name!r} pin {first_pin!r} has no <ref>-<pin> form"
            )
        reference = first_pin.rsplit("-", 1)[0]
        if reference not in info.places:
            raise ValueError(
                f"net {net_name!r} anchor reference {reference!r} is not in the DSN placement"
            )
        anchors.setdefault(reference, []).append(net_name)
    for names in anchors.values():
        names.sort()
    return anchors


def classify_components(
    spec: SplitSpec,
    info: DsnInfo,
    primary_pcb: bytes,
    d2_anchors: str,
    large_part_pins: int,
) -> tuple[list[FixedComponent], list[str]]:
    """Return the fixed components (with reasons) and movable references."""

    dsn_locked = {ref for ref, place in info.places.items() if place.locked}
    pcb_locked = {
        ref for ref, footprint in parse_pcb(primary_pcb).items() if footprint.locked
    }

    anchor_reasons: dict[str, list[str]] = {}
    if spec.layout == "d2" and d2_anchors == "per-net":
        anchor_reasons = _anchor_references(info)

    fixed: list[FixedComponent] = []
    movable: list[str] = []
    for reference, place in info.places.items():
        reasons: list[str] = []
        if reference in dsn_locked:
            reasons.append("existing_dsn_lock")
        if reference in pcb_locked:
            reasons.append("existing_kicad_lock")
        if spec.uses_d3_heuristic:
            prefix = reference_prefix(reference)
            if prefix in FIXED_REF_PREFIXES:
                reasons.append(f"ref_prefix:{prefix}")
            keyword = keyword_match(place.image)
            if keyword is not None:
                reasons.append(f"footprint_keyword:{keyword}")
            pin_count = info.image_pins.get(place.image, 0)
            if pin_count >= large_part_pins:
                reasons.append(f"pin_count:{pin_count}>={large_part_pins}")
        if reference in anchor_reasons:
            reasons.extend(
                f"d2_anchor:net={net_name}" for net_name in anchor_reasons[reference]
            )
        if reasons:
            fixed.append(
                FixedComponent(
                    reference=reference,
                    image=place.image,
                    reasons=reasons,
                )
            )
        else:
            movable.append(reference)
    fixed.sort(key=lambda component: component.reference)
    movable.sort()
    return fixed, movable


def patch_dsn(data: bytes, info: DsnInfo, fixed_refs: set[str]) -> tuple[bytes, int, int]:
    """Add ``(lock_type position)`` to fixed placements; return bytes/added/skipped."""

    edits: list[tuple[int, int, bytes]] = []
    added = 0
    already_locked = 0
    for reference in sorted(fixed_refs):
        place = info.places[reference]
        if place.locked:
            already_locked += 1
            continue
        if not data[place.end - 1 : place.end] == b")":
            raise ValueError(f"unexpected DSN place terminator for {reference!r}")
        edits.append((place.end - 1, place.end - 1, b" (lock_type position)"))
        added += 1
    return apply_edits(data, edits), added, already_locked


def patch_pcb(
    data: bytes,
    footprints: dict[str, PcbFootprint],
    fixed_refs: set[str],
    movable_refs: set[str],
) -> tuple[bytes, int, int]:
    """Ensure fixed footprints are locked in a PCB copy; return bytes/added/skipped."""

    for reference in sorted(movable_refs):
        footprint = footprints.get(reference)
        if footprint is None:
            raise ValueError(f"PCB copy is missing movable footprint {reference!r}")
        if footprint.locked:
            raise ValueError(
                f"footprint {reference!r} is locked in the PCB but movable in the DSN"
            )
    edits: list[tuple[int, int, bytes]] = []
    added = 0
    already_locked = 0
    for reference in sorted(fixed_refs):
        footprint = footprints.get(reference)
        if footprint is None:
            raise ValueError(f"PCB copy is missing fixed footprint {reference!r}")
        edit = _pcb_lock_edit(data, footprint)
        if edit is None:
            already_locked += 1
            continue
        edits.append(edit)
        added += 1
    return apply_edits(data, edits), added, already_locked


@dataclass
class BoardResult:
    board_id: str
    fixed: list[FixedComponent]
    movable: list[str]
    dsn_edits: int
    dsn_already_locked: int
    pcb_files: int
    pcb_edits: int
    pcb_already_locked: int
    dsn_bytes_added: int
    pcb_bytes_added: int


def process_board(
    spec: SplitSpec,
    board: BoardSource,
    out_split: Path,
    d2_anchors: str,
    large_part_pins: int,
) -> BoardResult:
    """Copy one board, apply its locks and verify the result."""

    # ---- copy the board + DSN directories/files -------------------------
    if spec.layout == "d2":
        target_board_dir = out_split / "boards"
        target_dsn_dir = out_split / "dsn"
        target_board_files = {
            source: target_board_dir / source.name for source in board.board_files
        }
        target_dsn_files = {
            source: target_dsn_dir / source.name for source in board.dsn_files
        }
    else:
        target_board_dir = out_split / "boards" / board.board_id
        target_dsn_dir = out_split / "dsn" / board.board_id
        target_board_files = {
            source: target_board_dir / source.name for source in board.board_files
        }
        target_dsn_files = {
            source: target_dsn_dir / source.name for source in board.dsn_files
        }
    for source, target in target_board_files.items():
        _copy_file(source, target)
    for source, target in target_dsn_files.items():
        _copy_file(source, target)

    dsn_target = target_dsn_dir / board.dsn_file.name
    pcb_target = target_board_files[board.pcb_file]
    primary_pcb_target = pcb_target

    # ---- classify from the source copies --------------------------------
    dsn_bytes = board.dsn_file.read_bytes()
    info = parse_dsn(dsn_bytes)
    primary_pcb_bytes = board.pcb_file.read_bytes()
    fixed, movable = classify_components(
        spec,
        info,
        primary_pcb_bytes,
        d2_anchors,
        large_part_pins,
    )
    fixed_refs = {component.reference for component in fixed}
    movable_refs = set(movable)
    if fixed_refs & movable_refs:  # pragma: no cover - defensive invariant
        raise AssertionError("component classified both fixed and movable")

    # ---- patch the DSN ---------------------------------------------------
    patched_dsn, dsn_edits, dsn_already_locked = patch_dsn(dsn_bytes, info, fixed_refs)
    if dsn_edits:
        dsn_target.write_bytes(patched_dsn)
    else:
        if patched_dsn != dsn_bytes:
            raise AssertionError("DSN patch reported no edits but changed bytes")
    if dsn_target.read_bytes() != patched_dsn:
        raise AssertionError(f"DSN write verification failed: {dsn_target}")
    patched_info = parse_dsn(patched_dsn)
    for reference in fixed_refs:
        if not patched_info.places[reference].locked:
            raise AssertionError(f"DSN lock missing after patch for {reference!r}")
    for reference in movable_refs:
        if patched_info.places[reference].locked:
            raise AssertionError(f"DSN lock unexpectedly present for {reference!r}")

    # ---- patch every .kicad_pcb copy of the board ------------------------
    pcb_sources: list[tuple[Path, Path]] = []
    for source, target in target_board_files.items():
        if source.suffix == ".kicad_pcb":
            pcb_sources.append((source, target))
    for source, target in target_dsn_files.items():
        if source.suffix == ".kicad_pcb":
            pcb_sources.append((source, target))
    if not pcb_sources:
        raise ValueError(f"{board.board_id}: no .kicad_pcb files to patch")
    pcb_edits = 0
    pcb_already_locked = 0
    pcb_bytes_added = 0
    for source, target in pcb_sources:
        source_bytes = source.read_bytes()
        footprints = parse_pcb(source_bytes)
        patched, added, skipped = patch_pcb(
            source_bytes, footprints, fixed_refs, movable_refs
        )
        # Smallest per-board copy may already match the target; write only when
        # bytes differ, but always verify the expected bytes are on disk.
        if patched != source_bytes:
            target.write_bytes(patched)
            pcb_bytes_added += len(patched) - len(source_bytes)
        elif target.read_bytes() != source_bytes:
            raise AssertionError(f"copied PCB {target} differs from source")
        pcb_edits += added
        pcb_already_locked += skipped
        patched_footprints = parse_pcb(patched)
        for reference in fixed_refs:
            if not patched_footprints[reference].locked:
                raise AssertionError(
                    f"KiCad lock missing after patch in {target.name} for {reference!r}"
                )
        for reference in movable_refs:
            if patched_footprints[reference].locked:
                raise AssertionError(
                    f"KiCad lock unexpectedly present in {target.name} for {reference!r}"
                )

    # ---- verify untouched copied files are byte-identical ---------------
    for source, target in target_board_files.items():
        if source.suffix == ".kicad_pcb":
            continue
        if target.read_bytes() != source.read_bytes():
            raise AssertionError(f"copied non-PCB file changed: {target}")
    for source, target in target_dsn_files.items():
        if source.suffix == ".kicad_pcb" or source == board.dsn_file:
            continue
        if target.read_bytes() != source.read_bytes():
            raise AssertionError(f"copied non-PCB file changed: {target}")
    # The primary unrouted PCB path run.py uses must exist at the expected place.
    if not primary_pcb_target.is_file():
        raise AssertionError(f"missing primary PCB {primary_pcb_target}")

    dsn_bytes_added = len(patched_dsn) - len(dsn_bytes)
    return BoardResult(
        board_id=board.board_id,
        fixed=fixed,
        movable=movable,
        dsn_edits=dsn_edits,
        dsn_already_locked=dsn_already_locked,
        pcb_files=len(pcb_sources),
        pcb_edits=pcb_edits,
        pcb_already_locked=pcb_already_locked,
        dsn_bytes_added=dsn_bytes_added,
        pcb_bytes_added=pcb_bytes_added,
    )


# ---------------------------------------------------------------------------
# Manifest generation
# ---------------------------------------------------------------------------


def _relative_to(path: Path, repo_root: Path) -> str:
    try:
        return path.resolve().relative_to(repo_root.resolve()).as_posix()
    except ValueError:
        return str(path)


def build_manifest(
    spec: SplitSpec,
    repo_root: Path,
    out_root: Path,
    results: list[BoardResult],
    d2_anchors: str,
    large_part_pins: int,
) -> dict[str, object]:
    """Build the per-split manifest object."""

    boards: dict[str, object] = {}
    zero_fixed: list[str] = []
    zero_movable: list[str] = []
    for result in results:
        if not result.fixed:
            zero_fixed.append(result.board_id)
        if not result.movable:
            zero_movable.append(result.board_id)
        boards[result.board_id] = {
            "fixed": [component.manifest_entry() for component in result.fixed],
            "movable": result.movable,
            "fixed_count": len(result.fixed),
            "movable_count": len(result.movable),
        }
    components = sum(len(result.fixed) + len(result.movable) for result in results)
    fixed_total = sum(len(result.fixed) for result in results)
    movable_total = sum(len(result.movable) for result in results)
    zero_fixed_expected = spec.layout == "d2" and d2_anchors == "none"
    rules: dict[str, object] = {
        "existing_locks": [
            "DSN (place ... (lock_type position))",
            "KiCad footprint (locked yes)",
        ],
        "d3_reference_prefixes": list(FIXED_REF_PREFIXES) if spec.uses_d3_heuristic else [],
        "d3_footprint_keywords": (
            list(KEYWORD_PHRASES) if spec.uses_d3_heuristic else []
        ),
        "large_part_pins": large_part_pins if spec.uses_d3_heuristic else None,
        "large_part_pins_source": "DSN library (image ...) (pin ...) count",
        "d2_anchors": d2_anchors if spec.layout == "d2" else None,
    }
    return {
        "schema": SCHEMA_VERSION,
        "split": spec.name,
        "label": spec.label,
        "sources": {
            "boards": _relative_to(repo_root / spec.boards_root, repo_root),
            "dsn": _relative_to(repo_root / spec.dsn_root, repo_root),
        },
        "output": _relative_to(out_root / spec.name, repo_root),
        "rules": rules,
        "counts": {
            "boards": len(results),
            "components": components,
            "fixed": fixed_total,
            "movable": movable_total,
            "zero_fixed": len(zero_fixed),
            "zero_movable": len(zero_movable),
        },
        "flags": {
            "zero_fixed": zero_fixed,
            "zero_movable": zero_movable,
            "zero_fixed_expected": zero_fixed_expected,
            "zero_movable_expected": False,
            "note": (
                "D2 boards are synthetic SamplePad boards; with --d2-anchors none the "
                "fixed set is intentionally empty for every board."
                if zero_fixed_expected
                else "Boards with zero fixed or zero movable components are reported; "
                "they are still valid dataset members (connector-only boards have no "
                "movable parts, pad-only boards have no mechanical parts)."
            ),
        },
        "patches": {
            "dsn_lock_attributes_added": sum(r.dsn_edits for r in results),
            "dsn_places_already_locked": sum(r.dsn_already_locked for r in results),
            "dsn_bytes_added": sum(r.dsn_bytes_added for r in results),
            "pcb_files_checked": sum(r.pcb_files for r in results),
            "pcb_lock_attributes_added": sum(r.pcb_edits for r in results),
            "pcb_lock_attributes_already_present": sum(
                r.pcb_already_locked for r in results
            ),
            "pcb_bytes_added": sum(r.pcb_bytes_added for r in results),
        },
        "boards": boards,
    }


def build_summary(out_root: Path) -> dict[str, object]:
    """Aggregate every manifest present under ``out_root/manifests``."""

    manifests_dir = out_root / "manifests"
    splits: dict[str, object] = {}
    for spec in SPLIT_SPECS.values():
        path = manifests_dir / f"{spec.name}.json"
        if not path.is_file():
            continue
        manifest = json.loads(path.read_text(encoding="utf-8"))
        splits[spec.name] = manifest.get("counts", {})
    totals = {
        "boards": sum(int(item.get("boards", 0)) for item in splits.values()),
        "components": sum(int(item.get("components", 0)) for item in splits.values()),
        "fixed": sum(int(item.get("fixed", 0)) for item in splits.values()),
        "movable": sum(int(item.get("movable", 0)) for item in splits.values()),
    }
    return {"schema": SCHEMA_VERSION, "splits": splits, "totals": totals}


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _parse_splits(raw: str) -> list[str]:
    names = [item.strip().lower() for item in raw.split(",") if item.strip()]
    unknown = [name for name in names if name not in SPLIT_SPECS]
    if unknown:
        raise argparse.ArgumentTypeError(
            f"unknown split(s) {unknown}; choose from {', '.join(SPLIT_SPECS)}"
        )
    if not names:
        raise argparse.ArgumentTypeError("at least one split is required")
    return names


def _prepare_split(
    spec: SplitSpec,
    repo_root: Path,
    out_root: Path,
    *,
    large_part_pins: int,
    d2_anchors: str,
    force: bool,
    d3c_ids: set[str],
) -> dict[str, object]:
    """Prepare one split and write its manifest; return the manifest."""

    out_split = out_root / spec.name
    out_resolved = out_root.resolve()
    for subdir in ("boards", "dsn"):
        target = (out_split / subdir).resolve()
        if target.exists():
            if not force:
                raise FileExistsError(
                    f"{target} already exists; pass --force to regenerate {spec.name}"
                )
            # Guard the recursive delete against an unexpected --out value.
            if out_resolved not in target.parents:
                raise ValueError(f"refusing to remove path outside output root: {target}")
            shutil.rmtree(target)
    boards = discover_boards(spec, repo_root, d3c_ids)
    (out_split / "boards").mkdir(parents=True, exist_ok=True)
    (out_split / "dsn").mkdir(parents=True, exist_ok=True)

    results: list[BoardResult] = []
    for index, board in enumerate(boards, 1):
        result = process_board(
            spec,
            board,
            out_split,
            d2_anchors=d2_anchors,
            large_part_pins=large_part_pins,
        )
        results.append(result)
        print(
            f"[{spec.name}] {index:>3}/{len(boards)} {board.board_id}: "
            f"fixed={len(result.fixed)} movable={len(result.movable)}",
            flush=True,
        )

    manifest = build_manifest(
        spec,
        repo_root,
        out_root,
        results,
        d2_anchors=d2_anchors,
        large_part_pins=large_part_pins,
    )
    manifests_dir = out_root / "manifests"
    manifests_dir.mkdir(parents=True, exist_ok=True)
    manifest_path = manifests_dir / f"{spec.name}.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2, sort_keys=False) + "\n", encoding="utf-8"
    )
    return manifest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="repository root holding reference/ (default: inferred from this script)",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=None,
        help="output root (default: <repo-root>/reference/pcbworld_data_d_star)",
    )
    parser.add_argument(
        "--splits",
        type=_parse_splits,
        default=list(SPLIT_SPECS),
        help="comma-separated subset of d2,d3a,d3b,d3c (default: all)",
    )
    parser.add_argument(
        "--large-part-pins",
        type=int,
        default=40,
        metavar="N",
        help="D3 only: fix footprints whose DSN image has at least N pins (default: 40)",
    )
    parser.add_argument(
        "--d2-anchors",
        nargs="?",
        const="per-net",
        choices=("none", "per-net"),
        default="per-net",
        help=(
            "D2 fixed components: 'per-net' (default; fix the component owning "
            "the first pin of every net) or 'none' (empty fixed set); bare "
            "--d2-anchors means 'per-net'"
        ),
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="overwrite existing boards/dsn directories for the selected splits",
    )
    args = parser.parse_args(argv)

    if args.large_part_pins < 1:
        parser.error("--large-part-pins must be a positive integer")
    repo_root = args.repo_root.resolve()
    out_root = (
        args.out.resolve()
        if args.out is not None
        else (repo_root / "reference" / "pcbworld_data_d_star").resolve()
    )
    d3c_ids: set[str] = set()
    d3c_list = Path(__file__).with_name("d3c_boards.txt")
    if d3c_list.is_file():
        d3c_ids = {
            line.strip()
            for line in d3c_list.read_text(encoding="utf-8").splitlines()
            if line.strip()
        }

    print(
        f"output root: {out_root}\n"
        f"large_part_pins={args.large_part_pins} d2_anchors={args.d2_anchors} "
        f"force={args.force}",
        flush=True,
    )
    for name in args.splits:
        spec = SPLIT_SPECS[name]
        manifest = _prepare_split(
            spec,
            repo_root,
            out_root,
            large_part_pins=args.large_part_pins,
            d2_anchors=args.d2_anchors,
            force=args.force,
            d3c_ids=d3c_ids,
        )
        counts = manifest["counts"]
        flags = manifest["flags"]
        zero_fixed = flags["zero_fixed"]
        zero_movable = flags["zero_movable"]
        print(
            f"[{spec.name}] DONE boards={counts['boards']} "
            f"components={counts['components']} fixed={counts['fixed']} "
            f"movable={counts['movable']} "
            f"zero_fixed={counts['zero_fixed']} zero_movable={counts['zero_movable']}",
            flush=True,
        )
        if zero_fixed:
            suffix = " (expected for D2 default)" if flags["zero_fixed_expected"] else ""
            print(f"[{spec.name}]   zero-fixed boards{suffix}: {', '.join(zero_fixed)}")
        if zero_movable:
            print(
                f"[{spec.name}]   zero-movable boards: {', '.join(zero_movable)}"
            )
        patches = manifest["patches"]
        print(
            f"[{spec.name}]   patches: dsn_locks={patches['dsn_lock_attributes_added']} "
            f"pcb_files={patches['pcb_files_checked']} "
            f"pcb_locks={patches['pcb_lock_attributes_added']} "
            f"bytes_added={patches['dsn_bytes_added'] + patches['pcb_bytes_added']}",
            flush=True,
        )

    summary = build_summary(out_root)
    manifests_dir = out_root / "manifests"
    manifests_dir.mkdir(parents=True, exist_ok=True)
    summary_path = manifests_dir / "summary.json"
    summary_path.write_text(
        json.dumps(summary, indent=2, sort_keys=False) + "\n", encoding="utf-8"
    )
    print(f"manifest summary: {summary_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
