from __future__ import annotations

import keyword
from typing import Any


class ReadOnlyPortError(ValueError):
    """Raised when a test attempts to drive an output port through a LucidView."""


class LucidValue:
    """Four-state aware value read from a LucidHandle."""

    __slots__ = ("binstr", "bits", "signed")

    def __init__(self, binstr: str, *, signed: bool = False) -> None:
        cleaned = binstr.lower().replace("_", "")
        if not cleaned:
            raise ValueError("LucidValue cannot be empty")
        self.binstr = cleaned
        self.bits = len(cleaned)
        self.signed = signed

    @property
    def is_resolvable(self) -> bool:
        return all(ch in ("0", "1") for ch in self.binstr)

    def to_unsigned(self) -> int:
        if not self.is_resolvable:
            raise ValueError(f"value '{self.binstr}' contains unresolved bits")
        return int(self.binstr, 2)

    def to_signed(self) -> int:
        unsigned = self.to_unsigned()
        if self.binstr[0] == "1":
            return unsigned - (1 << self.bits)
        return unsigned

    def __int__(self) -> int:
        return self.to_signed() if self.signed else self.to_unsigned()

    def __index__(self) -> int:
        return int(self)

    def __bool__(self) -> bool:
        return int(self) != 0

    def _coerce_other(self, other: Any) -> int | str | None:
        if isinstance(other, LucidValue):
            if self.is_resolvable and other.is_resolvable:
                return int(other)
            return other.binstr
        if isinstance(other, bool):
            return int(other)
        if isinstance(other, int):
            return other
        if isinstance(other, str):
            return other.lower().replace("_", "")
        # Support cocotb Logic / LogicArray values if compared directly.
        if hasattr(other, "is_resolvable"):
            if getattr(other, "is_resolvable"):
                return int(other)
            return str(other).lower()
        return None

    def __eq__(self, other: Any) -> bool:
        coerced = self._coerce_other(other)
        if coerced is None:
            return NotImplemented
        if isinstance(coerced, str):
            return self.binstr == coerced
        if not self.is_resolvable:
            return False
        return int(self) == coerced

    def __ne__(self, other: Any) -> bool:
        eq = self.__eq__(other)
        if eq is NotImplemented:
            return NotImplemented
        return not eq

    def __lt__(self, other: Any) -> bool:
        coerced = self._coerce_other(other)
        if not isinstance(coerced, int):
            return NotImplemented
        return int(self) < coerced

    def __le__(self, other: Any) -> bool:
        coerced = self._coerce_other(other)
        if not isinstance(coerced, int):
            return NotImplemented
        return int(self) <= coerced

    def __gt__(self, other: Any) -> bool:
        coerced = self._coerce_other(other)
        if not isinstance(coerced, int):
            return NotImplemented
        return int(self) > coerced

    def __ge__(self, other: Any) -> bool:
        coerced = self._coerce_other(other)
        if not isinstance(coerced, int):
            return NotImplemented
        return int(self) >= coerced

    def __add__(self, other: Any) -> int:
        if isinstance(other, (int, LucidValue)):
            return int(self) + int(other)
        return NotImplemented

    def __radd__(self, other: Any) -> int:
        if isinstance(other, int):
            return other + int(self)
        return NotImplemented

    def __sub__(self, other: Any) -> int:
        if isinstance(other, (int, LucidValue)):
            return int(self) - int(other)
        return NotImplemented

    def __rsub__(self, other: Any) -> int:
        if isinstance(other, int):
            return other - int(self)
        return NotImplemented

    def __and__(self, other: Any) -> int:
        if isinstance(other, (int, LucidValue)):
            return int(self) & int(other)
        return NotImplemented

    def __or__(self, other: Any) -> int:
        if isinstance(other, (int, LucidValue)):
            return int(self) | int(other)
        return NotImplemented

    def __xor__(self, other: Any) -> int:
        if isinstance(other, (int, LucidValue)):
            return int(self) ^ int(other)
        return NotImplemented

    def __rshift__(self, other: Any) -> int:
        if isinstance(other, (int, LucidValue)):
            return int(self) >> int(other)
        return NotImplemented

    def __lshift__(self, other: Any) -> int:
        if isinstance(other, (int, LucidValue)):
            return int(self) << int(other)
        return NotImplemented

    def __invert__(self) -> int:
        return ~int(self)

    def __format__(self, format_spec: str) -> str:
        if not format_spec:
            return str(self)
        if self.is_resolvable:
            return format(int(self), format_spec)
        return format(self.binstr, format_spec)

    def __str__(self) -> str:
        return self.binstr

    def __repr__(self) -> str:
        if self.is_resolvable:
            return f"LucidValue({int(self)}, bits={self.bits}, signed={self.signed})"
        return f"LucidValue({self.binstr!r}, bits={self.bits}, signed={self.signed})"


def _sim_phase_key() -> tuple[int, int] | None:
    try:
        from cocotb.triggers import current_gpi_trigger
        from cocotb.utils import get_sim_time

        return (int(get_sim_time("step")), id(current_gpi_trigger()))
    except Exception:
        return None


def _read_raw_bits(raw: Any, total_bits: int) -> str:
    val = raw.value
    if isinstance(val, bool):
        s = "1" if val else "0"
    elif isinstance(val, int):
        s = format(val & ((1 << total_bits) - 1), f"0{total_bits}b")
    else:
        s = str(val).lower().replace("_", "")
    if len(s) < total_bits:
        s = ("0" * (total_bits - len(s))) + s
    elif len(s) > total_bits:
        s = s[-total_bits:]
    return s


def _write_raw_bits(raw: Any, bitstr: str) -> None:
    if all(ch in ("0", "1") for ch in bitstr):
        raw.value = int(bitstr, 2)
    else:
        raw.value = bitstr


class _PortState:
    __slots__ = ("raw", "name", "direction", "total_bits", "_pending_key", "_pending_bits")

    def __init__(self, raw: Any, name: str, direction: str, total_bits: int) -> None:
        self.raw = raw
        self.name = name
        self.direction = direction
        self.total_bits = total_bits
        self._pending_key: tuple[int, int] | None = None
        self._pending_bits: str | None = None

    def read_bits(self) -> str:
        key = _sim_phase_key()
        if key is not None and key == self._pending_key and self._pending_bits is not None:
            return self._pending_bits
        self._pending_key = None
        self._pending_bits = None
        return _read_raw_bits(self.raw, self.total_bits)

    def write_slice(self, lsb: int, bits: int, slice_bits: str) -> None:
        if lsb == 0 and bits == self.total_bits:
            full = slice_bits
        else:
            current = self.read_bits()
            start = self.total_bits - lsb - bits
            end = self.total_bits - lsb
            full = current[:start] + slice_bits + current[end:]
        key = _sim_phase_key()
        if key is not None:
            self._pending_key = key
            self._pending_bits = full
        _write_raw_bits(self.raw, full)


def _encode_value(value: Any, bits: int, signed: bool, label: str) -> str:
    if isinstance(value, LucidValue):
        if value.bits > bits:
            raise ValueError(
                f"value of width {value.bits} is wider than '{label}' ({bits} bits)"
            )
        if value.is_resolvable:
            return _encode_value(int(value), bits, signed, label)
        return ("0" * (bits - value.bits)) + value.binstr

    if isinstance(value, bool):
        value = int(value)

    if isinstance(value, int):
        if signed:
            min_val = -(1 << (bits - 1))
            max_val = (1 << (bits - 1)) - 1
            if value < min_val or value > max_val:
                raise ValueError(
                    f"signed value {value} does not fit in '{label}' ({bits} signed bits, "
                    f"range [{min_val}, {max_val}])"
                )
        else:
            max_val = (1 << bits) - 1
            if value < 0 or value > max_val:
                raise ValueError(
                    f"unsigned value {value} does not fit in '{label}' ({bits} bits, "
                    f"range [0, {max_val}])"
                )
        mask = (1 << bits) - 1
        return format(value & mask, f"0{bits}b")

    if isinstance(value, str):
        cleaned = value.lower().replace("_", "")
        if not cleaned or any(ch not in "01xz" for ch in cleaned):
            raise ValueError(f"invalid bit string {value!r} for '{label}'")
        if len(cleaned) > bits:
            raise ValueError(
                f"bit string of width {len(cleaned)} is wider than '{label}' ({bits} bits)"
            )
        return ("0" * (bits - len(cleaned))) + cleaned

    # Support cocotb Logic / LogicArray directly.
    if hasattr(value, "is_resolvable"):
        s = str(value).lower()
        if len(s) > bits:
            raise ValueError(
                f"value of width {len(s)} is wider than '{label}' ({bits} bits)"
            )
        return ("0" * (bits - len(s))) + s

    raise TypeError(f"cannot assign {type(value).__name__} to '{label}'")


class LucidHandle:
    """View over a Lucid port or any indexed array/bit/struct slice within it."""

    def __init__(
        self,
        port_state: _PortState,
        *,
        lsb: int,
        bits: int,
        signed: bool,
        layout: dict[str, Any],
        path: str,
    ) -> None:
        self._state = port_state
        self._raw = port_state.raw
        self._lsb = lsb
        self._bits = bits
        self._signed = signed
        self._layout = layout
        self._path = path
        self._struct_members: dict[str, tuple[str, int, int, bool, dict[str, Any]]] = {}
        if layout.get("kind") == "struct":
            members = layout.get("members", [])
            member_names = {entry[0] for entry in members}
            for entry in members:
                name, m_lsb, m_bits, m_signed, m_layout = entry
                record = (name, int(m_lsb), int(m_bits), bool(m_signed), m_layout)
                self._struct_members[name] = record
                if keyword.iskeyword(name) and f"{name}_" not in member_names:
                    self._struct_members[f"{name}_"] = record

    @property
    def direction(self) -> str:
        return self._state.direction

    @property
    def signed(self) -> bool:
        return self._signed

    @property
    def bits(self) -> int:
        return self._bits

    @property
    def value(self) -> LucidValue:
        full = self._state.read_bits()
        start = self._state.total_bits - self._lsb - self._bits
        end = self._state.total_bits - self._lsb
        return LucidValue(full[start:end], signed=self._signed)

    @value.setter
    def value(self, new_value: Any) -> None:
        if self._state.direction == "output":
            raise ReadOnlyPortError(f"cannot write to output port '{self._path}'")
        encoded = _encode_value(new_value, self._bits, self._signed, self._path)
        self._state.write_slice(self._lsb, self._bits, encoded)

    def __len__(self) -> int:
        kind = self._layout.get("kind")
        if kind == "array":
            return int(self._layout["len"])
        if kind == "bits":
            return self._bits
        raise TypeError(f"struct port '{self._path}' has no length")

    def __getitem__(self, index: int) -> LucidHandle:
        if not isinstance(index, int) or isinstance(index, bool):
            raise TypeError(f"index must be an integer, got {type(index).__name__}")
        kind = self._layout.get("kind")
        if kind == "array":
            length = int(self._layout["len"])
            stride = int(self._layout["stride"])
            resolved = index + length if index < 0 else index
            if resolved < 0 or resolved >= length:
                raise IndexError(
                    f"index {index} out of range for '{self._path}' of length {length}"
                )
            return LucidHandle(
                self._state,
                lsb=self._lsb + resolved * stride,
                bits=stride,
                signed=self._signed,
                layout=self._layout["elem"],
                path=f"{self._path}[{resolved}]",
            )
        if kind == "bits":
            resolved = index + self._bits if index < 0 else index
            if resolved < 0 or resolved >= self._bits:
                raise IndexError(
                    f"bit index {index} out of range for '{self._path}' ({self._bits} bits)"
                )
            return LucidHandle(
                self._state,
                lsb=self._lsb + resolved,
                bits=1,
                signed=False,
                layout={"kind": "bits"},
                path=f"{self._path}[{resolved}]",
            )
        raise TypeError(f"struct port '{self._path}' is not indexable")

    def __getattr__(self, name: str) -> Any:
        if name in self._struct_members:
            member_name, m_lsb, m_bits, m_signed, m_layout = self._struct_members[name]
            return LucidHandle(
                self._state,
                lsb=self._lsb + m_lsb,
                bits=m_bits,
                signed=m_signed,
                layout=m_layout,
                path=f"{self._path}.{member_name}",
            )
        raise AttributeError(f"'{self._path}' has no member '{name}'")

    def __dir__(self) -> list[str]:
        base = list(super().__dir__())
        base.extend(self._struct_members.keys())
        return sorted(set(base))

    def __repr__(self) -> str:
        return (
            f"LucidHandle({self._path!r}, lsb={self._lsb}, bits={self._bits}, "
            f"signed={self._signed}, direction={self._state.direction!r})"
        )


_LOGIC_PROXY_CLS: type | None = None


def _get_logic_proxy_class() -> type | None:
    global _LOGIC_PROXY_CLS
    if _LOGIC_PROXY_CLS is not None:
        return _LOGIC_PROXY_CLS
    try:
        from cocotb.handle import LogicObject
    except Exception:
        return None

    class _LucidLogicProxy(LucidHandle, LogicObject):
        """1-bit full-port LucidHandle that also satisfies isinstance(..., LogicObject)."""

        def __init__(
            self,
            port_state: _PortState,
            *,
            lsb: int,
            bits: int,
            signed: bool,
            layout: dict[str, Any],
            path: str,
        ) -> None:
            LucidHandle.__init__(
                self,
                port_state,
                lsb=lsb,
                bits=bits,
                signed=signed,
                layout=layout,
                path=path,
            )
            self._handle = getattr(port_state.raw, "_handle", None)

        @property
        def rising_edge(self) -> Any:
            return self._raw.rising_edge

        @property
        def falling_edge(self) -> Any:
            return self._raw.falling_edge

        @property
        def value_change(self) -> Any:
            return self._raw.value_change

        @property
        def _edge(self) -> Any:
            return self._raw._edge

        def get(self) -> Any:
            return self._raw.get()

        def set(self, value: Any) -> None:
            if self._state.direction == "output":
                raise ReadOnlyPortError(f"cannot write to output port '{self._path}'")
            self._raw.set(value)

    _LOGIC_PROXY_CLS = _LucidLogicProxy
    return _LOGIC_PROXY_CLS


def _wrap_port(raw: Any, port: dict[str, Any]) -> LucidHandle:
    name = str(port["lucid_name"])
    direction = str(port["direction"])
    bits = int(port["bits"])
    signed = bool(port["signed"])
    layout = port["layout"]
    state = _PortState(raw, name, direction, bits)
    proxy_cls = _get_logic_proxy_class()
    if proxy_cls is not None and bits == 1 and layout.get("kind") == "bits":
        try:
            from cocotb.handle import LogicObject

            if isinstance(raw, LogicObject):
                return proxy_cls(
                    state,
                    lsb=0,
                    bits=bits,
                    signed=signed,
                    layout=layout,
                    path=name,
                )
        except Exception:
            pass
    return LucidHandle(
        state,
        lsb=0,
        bits=bits,
        signed=signed,
        layout=layout,
        path=name,
    )


class LucidView:
    """Top-module port view exposing Lucid names, arrays, structs, and keyword aliases."""

    def __init__(self, dut: Any, ports: list[dict[str, Any]]) -> None:
        object.__setattr__(self, "_dut", dut)
        handles: dict[str, LucidHandle] = {}
        declared_names = {str(port["lucid_name"]) for port in ports}
        for port in ports:
            lucid_name = str(port["lucid_name"])
            sv_name = str(port["sv_name"])
            raw = getattr(dut, sv_name)
            handle = _wrap_port(raw, port)
            handles[lucid_name] = handle
            if keyword.iskeyword(lucid_name) and f"{lucid_name}_" not in declared_names:
                handles[f"{lucid_name}_"] = handle
        object.__setattr__(self, "_handles", handles)

    @property
    def dut(self) -> Any:
        return object.__getattribute__(self, "_dut")

    def __getattr__(self, name: str) -> LucidHandle:
        handles = object.__getattribute__(self, "_handles")
        if name in handles:
            return handles[name]
        raise AttributeError(f"LucidView has no port '{name}'")

    def __getitem__(self, name: str) -> LucidHandle:
        handles = object.__getattribute__(self, "_handles")
        if name in handles:
            return handles[name]
        raise KeyError(name)

    def __setattr__(self, name: str, value: Any) -> None:
        raise AttributeError(
            f"assign to '{name}.value' instead of replacing port handle '{name}'"
        )

    def __dir__(self) -> list[str]:
        handles = object.__getattribute__(self, "_handles")
        return sorted(set(list(super().__dir__()) + list(handles.keys())))
