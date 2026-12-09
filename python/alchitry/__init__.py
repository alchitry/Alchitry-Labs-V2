from __future__ import annotations

import json
import os
import re
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path
from typing import Any, Callable, TypeVar

from .lucid import LucidHandle, LucidValue, LucidView, ReadOnlyPortError

__all__ = [
    "LucidHandle",
    "LucidValue",
    "LucidView",
    "ReadOnlyPortError",
    "TargetSpec",
    "clock",
    "current_target",
    "lucid",
    "manifest",
    "reset",
    "target",
]

_T = TypeVar("_T")
_MANIFEST_CACHE: tuple[str, dict[str, Any]] | None = None

_FREQ_RE = re.compile(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*([a-zA-Z]*)\s*$")
_FREQ_SCALE: dict[str, Decimal] = {
    "": Decimal("1"),
    "hz": Decimal("1"),
    "khz": Decimal("1000"),
    "mhz": Decimal("1000000"),
    "ghz": Decimal("1000000000"),
}


@dataclass(frozen=True)
class TargetSpec:
    module: str
    params: dict[str, Any]
    simulator: str | None = None


def target(
    module: str,
    *,
    simulator: str | None = None,
    **params: Any,
) -> Callable[[_T], _T]:
    """Attach a Lucid target module, parameter overrides, and optional simulator to a test."""
    spec = TargetSpec(module=module, params=dict(params), simulator=simulator)

    def decorator(obj: _T) -> _T:
        setattr(obj, "_alchitry_target", spec)
        inner = getattr(obj, "func", None)
        if inner is not None:
            setattr(inner, "_alchitry_target", spec)
        return obj

    return decorator


def manifest() -> dict[str, Any]:
    """Return the parsed sim_manifest.json for the active simulation."""
    global _MANIFEST_CACHE
    path = os.environ.get("ALCHITRY_SIM_MANIFEST")
    if not path:
        raise RuntimeError("ALCHITRY_SIM_MANIFEST is not set")
    if _MANIFEST_CACHE is not None and _MANIFEST_CACHE[0] == path:
        return _MANIFEST_CACHE[1]
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    _MANIFEST_CACHE = (path, data)
    return data


def current_target() -> dict[str, Any]:
    """Return the SimTarget entry from the active manifest for the running target."""
    data = manifest()
    target_id = os.environ.get("ALCHITRY_SIM_TARGET")
    targets = data.get("targets", [])
    if target_id:
        for entry in targets:
            if entry.get("id") == target_id:
                return entry
    if len(targets) == 1:
        return targets[0]
    raise RuntimeError(f"target '{target_id}' not found in sim manifest")


def lucid(dut: Any, ports: list[dict[str, Any]] | None = None) -> LucidView:
    """Return a Lucid-named view of the DUT's top-level ports."""
    if ports is None:
        ports = current_target()["ports"]
    return LucidView(dut, ports)


def _parse_frequency_hz(freq: str | float | int | Decimal) -> Decimal:
    if isinstance(freq, (int, Decimal)):
        hz = Decimal(freq)
    elif isinstance(freq, float):
        hz = Decimal(str(freq))
    elif isinstance(freq, str):
        match = _FREQ_RE.match(freq)
        if not match:
            raise ValueError(f"invalid clock frequency '{freq}'")
        number = Decimal(match.group(1))
        unit = match.group(2).lower()
        scale = _FREQ_SCALE.get(unit)
        if scale is None:
            raise ValueError(f"unknown frequency unit '{match.group(2)}' in '{freq}'")
        hz = number * scale
    else:
        raise TypeError(f"unsupported frequency type: {type(freq).__name__}")
    if hz <= 0:
        raise ValueError(f"clock frequency must be positive, got {freq!r}")
    return hz


def _period_for_frequency(freq: str | float | int | Decimal) -> tuple[int | Decimal, str]:
    hz = _parse_frequency_hz(freq)
    # Try ns first for clean integer periods (e.g. 100MHz -> 10 ns, 50MHz -> 20 ns).
    for scale, unit in (
        (Decimal("1000000000"), "ns"),
        (Decimal("1000000000000"), "ps"),
        (Decimal("1000000000000000"), "fs"),
    ):
        period = scale / hz
        if period == period.to_integral_value() and period >= 2:
            return int(period), unit
    period_ps = (Decimal("1000000000000") / hz).quantize(Decimal("1"))
    return max(2, int(period_ps)), "ps"


def _unwrap_signal(signal: Any) -> Any:
    return getattr(signal, "_raw", signal)


def clock(
    signal: Any,
    freq: str | float | int | Decimal,
    *,
    start: bool = True,
) -> Any:
    """Create (and by default start) a cocotb Clock driving `signal` at `freq`."""
    import cocotb
    from cocotb.clock import Clock

    raw = _unwrap_signal(signal)
    period, unit = _period_for_frequency(freq)
    clk = Clock(raw, period, unit=unit)
    if start:
        cocotb.start_soon(clk.start())
    return clk


async def reset(
    signal: Any,
    *,
    cycles: int = 2,
    active_low: bool = False,
    clock: Any = None,
) -> None:
    """Assert reset for `cycles` clock cycles (or time steps), then deassert it."""
    from cocotb.triggers import ClockCycles, Timer

    active = 0 if active_low else 1
    inactive = 1 if active_low else 0
    signal.value = active
    if clock is not None:
        await ClockCycles(_unwrap_signal(clock), cycles)
    else:
        await Timer(max(1, cycles) * 10, unit="ns")
    signal.value = inactive
