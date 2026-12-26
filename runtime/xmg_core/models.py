# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Typed domain models for the XMG diagnostic CLI.

Only Python's standard library is used.  All models are JSON-serialisable via
:func:`to_jsonable`.
"""

from __future__ import annotations

from dataclasses import asdict, dataclass, field, is_dataclass
from enum import Enum
from typing import Any, Optional


class Status(str, Enum):
    """Availability / verification status of a feature.

    * SUPPORTED    - implemented and verified for the detected hardware.
    * READ_ONLY    - safe, read-only access is available (no writes).
    * EXPERIMENTAL - code exists but has not been validated on this hardware.
    * UNSUPPORTED  - not available on the detected hardware/configuration.
    * UNVERIFIED   - protocol known from static analysis, but no verified
                     implementation is enabled (fail-closed default).
    """

    SUPPORTED = "supported"
    READ_ONLY = "read-only"
    EXPERIMENTAL = "experimental"
    UNSUPPORTED = "unsupported"
    UNVERIFIED = "unverified"


@dataclass
class Capability:
    id: str
    title: str
    status: Status
    detail: str
    evidence: list[str] = field(default_factory=list)
    approval_required: bool = False


@dataclass
class Identification:
    sys_vendor: Optional[str] = None
    product_name: Optional[str] = None
    product_version: Optional[str] = None
    board_vendor: Optional[str] = None
    board_name: Optional[str] = None
    board_version: Optional[str] = None
    bios_vendor: Optional[str] = None
    bios_version: Optional[str] = None
    bios_date: Optional[str] = None
    kernel_release: Optional[str] = None
    machine: Optional[str] = None
    acpi_inou_present: bool = False
    wmi_getsetulong_present: bool = False
    wmi_event_present: bool = False
    ite_hid_present: bool = False
    uniwill_laptop_loaded: bool = False
    known_target_board: bool = False
    profile_verified: bool = False
    notes: list[str] = field(default_factory=list)


@dataclass
class BatteryInfo:
    name: str
    status: Optional[str] = None
    capacity_percent: Optional[int] = None
    charge_now_uah: Optional[int] = None
    charge_full_uah: Optional[int] = None
    charge_full_design_uah: Optional[int] = None
    voltage_now_uv: Optional[int] = None
    current_now_ua: Optional[int] = None
    cycle_count: Optional[int] = None
    technology: Optional[str] = None
    model_name: Optional[str] = None
    manufacturer: Optional[str] = None
    power_supply_type: Optional[str] = None
    charge_control_start_threshold: Optional[int] = None
    charge_control_end_threshold: Optional[int] = None
    charge_behaviour: Optional[str] = None
    charge_type: Optional[str] = None


@dataclass
class ThresholdInfo:
    status: Status
    start_percent: Optional[int] = None
    end_percent: Optional[int] = None
    source: str = ""
    detail: str = ""
    approval_required: bool = False


@dataclass
class ThermalReading:
    source: str
    label: str
    temp_c: Optional[float]
    raw_millidegrees: Optional[int] = None


@dataclass
class FanReading:
    source: str
    label: str
    rpm: Optional[int] = None
    pwm: Optional[int] = None
    pwm_enable: Optional[int] = None
    max_pwm: Optional[int] = None


@dataclass
class HidReportSummary:
    usage_page: Optional[int] = None
    usage: Optional[int] = None
    input_bytes: list[int] = field(default_factory=list)
    output_bytes: list[int] = field(default_factory=list)
    feature_bytes: list[int] = field(default_factory=list)
    report_ids: list[int] = field(default_factory=list)


@dataclass
class IteDeviceInfo:
    hid_id: str
    name: str
    hid_phys: Optional[str] = None
    driver: Optional[str] = None
    usb_vid: Optional[int] = None
    usb_pid: Optional[int] = None
    hidraw: Optional[str] = None
    report_descriptor_hex: Optional[str] = None
    report_summary: Optional[HidReportSummary] = None
    reference_driver_match: bool = False
    notes: list[str] = field(default_factory=list)


@dataclass
class LightingStateInfo:
    status: Status
    backend: str = "none"
    power_on: Optional[bool] = None
    brightness: Optional[int] = None
    max_brightness: Optional[int] = None
    effect: Optional[str] = None
    detail: str = ""
    approval_required: bool = False


@dataclass
class FanBoostInfo:
    status: Status
    active: Optional[bool] = None
    performance_mode: Optional[str] = None
    performance_profile_verified: Optional[bool] = None
    led_color: Optional[str] = None
    control_raw: Optional[int] = None
    status_raw: Optional[int] = None
    trigger_raw: Optional[int] = None
    support: Optional[bool] = None
    bit6_status_consistent: Optional[bool] = None
    pl1l_raw: Optional[int] = None
    pl2l_raw: Optional[int] = None
    fpms_raw: Optional[int] = None
    main_fan_rpm: Optional[int] = None
    second_fan_rpm: Optional[int] = None
    pwm1_raw: Optional[int] = None
    pwm2_raw: Optional[int] = None
    ec_temp_c: Optional[int] = None
    raw: dict[str, str] = field(default_factory=dict)
    source: str = ""
    detail: str = ""
    approval_required: bool = False


@dataclass
class ControlResult:
    ok: bool
    status: Status
    detail: str
    write_performed: bool = False
    recovery_used: bool = False


def to_jsonable(obj: Any) -> Any:
    """Recursively convert dataclasses and Enums into JSON-safe values."""
    if isinstance(obj, Enum):
        return obj.value
    if is_dataclass(obj):
        return {k: to_jsonable(v) for k, v in asdict(obj).items()}
    if isinstance(obj, dict):
        return {str(k): to_jsonable(v) for k, v in obj.items()}
    if isinstance(obj, (list, tuple)):
        return [to_jsonable(v) for v in obj]
    return obj
