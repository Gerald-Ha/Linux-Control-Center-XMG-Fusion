// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Translate the 6-point LCC fan editor into a validated native 16-row EC table.

pub const CUSTOM_PROFILE_ID: &str = "custom_lcc_curve";
pub const ANCHOR_TEMP_C: u8 = 48;
pub const ANCHOR_DUTY_PCT: u8 = 25;
pub const MIN_DUTY_PCT: u8 = 25;
pub const END_DUTY_PCT: u8 = 100;
/// The last CPU point must reach 100% regular fan power by 90 °C.
pub const MAX_CPU_END_TEMP_C: u8 = 90;
/// The GPU curve uses a stricter endpoint than the CPU curve. This is derived
/// from the existing conservative GPU safety research: kernel GPU warning at
/// 85 °C, battery-runner abort above 85 °C, NVIDIA target temperature 87 °C
/// (local nvidia-smi) and vendor tables reaching 100% by 76 °C GPU.
pub const MAX_GPU_END_TEMP_C: u8 = 85;
pub const MIN_POINT_GAP_C: u8 = 2;

pub fn validate_productive_curves(cpu: &[u8; 6], gpu: &[u8; 6]) -> Result<(), &'static str> {
    for c in [cpu, gpu] {
        if c.iter().any(|v| *v < MIN_DUTY_PCT || *v > 100) {
            return Err("curve_err_min_duty");
        }
        if c[0] != ANCHOR_DUTY_PCT {
            return Err("curve_err_anchor");
        }
        if c.windows(2).any(|w| w[1] < w[0]) {
            return Err("curve_err_monotonic");
        }
        // The final curve point is a mandatory 100% safety endpoint; its
        // vertical position is locked and duty above it is always 100%.
        if c[5] != END_DUTY_PCT {
            return Err("curve_err_endpoint_duty");
        }
    }
    Ok(())
}

fn validate_temps_with_limit(
    temps: &[u8; 6],
    max_end_c: u8,
    endpoint_err: &'static str,
) -> Result<(), &'static str> {
    if temps[0] != ANCHOR_TEMP_C {
        return Err("curve_err_anchor");
    }
    if temps.windows(2).any(|w| w[1] < w[0] + MIN_POINT_GAP_C) || temps[5] > 100 {
        return Err("curve_err_temps");
    }
    if temps[5] > max_end_c {
        return Err(endpoint_err);
    }
    Ok(())
}

pub fn validate_cpu_temps(temps: &[u8; 6]) -> Result<(), &'static str> {
    validate_temps_with_limit(temps, MAX_CPU_END_TEMP_C, "curve_err_endpoint_temp")
}

pub fn validate_gpu_temps(temps: &[u8; 6]) -> Result<(), &'static str> {
    validate_temps_with_limit(temps, MAX_GPU_END_TEMP_C, "curve_err_gpu_endpoint_temp")
}

/// Backward-compatible CPU temperature validation entry point.
pub fn validate_temps(temps: &[u8; 6]) -> Result<(), &'static str> {
    validate_cpu_temps(temps)
}

pub fn build_native_curve(
    cpu_temps: &[u8; 6],
    gpu_temps: &[u8; 6],
    cpu: &[u8; 6],
    gpu: &[u8; 6],
    hyst_down: u8,
) -> Result<[u8; 96], &'static str> {
    validate_productive_curves(cpu, gpu)?;
    validate_cpu_temps(cpu_temps)?;
    validate_gpu_temps(gpu_temps)?;
    if !(1..=10).contains(&hyst_down) {
        return Err("curve_err_range");
    }
    let mut t = [0u8; 96];
    for (base, temps, curve) in [(0usize, cpu_temps, cpu), (0x30usize, gpu_temps, gpu)] {
        t[base..base + 5].copy_from_slice(&temps[1..6]);
        for i in 5..16 {
            t[base + i] = 255;
        }
        t[base + 0x10] = 0;
        for i in 1..6 {
            let exit = temps[i].saturating_sub(hyst_down).max(1);
            t[base + 0x10 + i] = exit;
        }
        for i in 6..16 {
            t[base + 0x10 + i] = 255;
        }
        for i in 0..6 {
            t[base + 0x20 + i] = curve[i] * 2;
        }
        for i in 6..16 {
            t[base + 0x20 + i] = 200;
        }
    }
    Ok(t)
}

pub fn hex_table(t: &[u8; 96]) -> String {
    let mut s = String::with_capacity(192);
    for b in t {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Parse a 192-character lowercase/uppercase hex native table.
pub fn parse_hex_table(hex: &str) -> Result<[u8; 96], &'static str> {
    let raw = hex.trim().as_bytes();
    if raw.len() != 192 {
        return Err("curve_err_table_len");
    }
    let mut out = [0u8; 96];
    for (i, byte) in out.iter_mut().enumerate() {
        let hi = (raw[2 * i] as char).to_digit(16).ok_or("curve_err_table_hex")?;
        let lo = (raw[2 * i + 1] as char).to_digit(16).ok_or("curve_err_table_hex")?;
        *byte = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedNativeCurve {
    pub temps: [[u8; 6]; 2],
    pub curves: [[u8; 6]; 2],
    pub hysteresis_down: u8,
}

/// Decode a validated 6-point native LCC table (as built by
/// `build_native_curve` with the fixed hysteresis-down value 2) back into the
/// editor points. Used to repopulate the GUI curve editor from a saved
/// boot-restore target after a cold restart. Only exact canonical tables are
/// accepted; malformed/foreign layouts fail closed.
pub fn decode_native_curve(t: &[u8; 96]) -> Result<DecodedNativeCurve, &'static str> {
    validate_native_endpoint(t)?;
    let mut all_temps = [[0u8; 6]; 2];
    let mut all_curves = [[0u8; 6]; 2];
    for (ch, base) in [(0usize, 0usize), (1usize, 0x30usize)] {
        if t[base + 5..base + 16].iter().any(|v| *v != 255)
            || t[base + 0x10] != 0
            || t[base + 0x16..base + 0x20].iter().any(|v| *v != 255)
            || t[base + 0x26..base + 0x30].iter().any(|v| *v != 200)
        {
            return Err("curve_err_temps");
        }
        let mut temps = [ANCHOR_TEMP_C; 6];
        temps[1..6].copy_from_slice(&t[base..base + 5]);
        let mut curves = [0u8; 6];
        for i in 0..6 {
            let raw = t[base + 0x20 + i];
            if !raw.is_multiple_of(2) {
                return Err("curve_err_range");
            }
            curves[i] = raw / 2;
        }
        for i in 1..6 {
            if t[base + 0x10 + i] != temps[i].saturating_sub(2).max(1) {
                return Err("curve_err_temps");
            }
        }
        all_temps[ch] = temps;
        all_curves[ch] = curves;
    }
    validate_productive_curves(&all_curves[0], &all_curves[1])?;
    validate_cpu_temps(&all_temps[0])?;
    validate_gpu_temps(&all_temps[1])?;
    Ok(DecodedNativeCurve {
        temps: all_temps,
        curves: all_curves,
        hysteresis_down: 2,
    })
}

/// Validate the mandatory endpoint of a raw 96-byte native XMG/LCC table.
/// Used by recovery/import paths so a manipulated table cannot bypass the
/// editor limits: both channels must end at 100% and respect the per-channel
/// maximum endpoint temperature.
pub fn validate_native_endpoint(t: &[u8; 96]) -> Result<(), &'static str> {
    for (base, max_temp, err) in [
        (0usize, MAX_CPU_END_TEMP_C, "curve_err_endpoint_temp"),
        (0x30usize, MAX_GPU_END_TEMP_C, "curve_err_gpu_endpoint_temp"),
    ] {
        let up = &t[base..base + 16];
        let down = &t[base + 0x10..base + 0x20];
        let duty = &t[base + 0x20..base + 0x30];
        if down[0] != 0 || up[15] != 255 {
            return Err("curve_err_temps");
        }
        let mut active_last = 0usize;
        for i in 1..16 {
            if up[i - 1] == 255 {
                break;
            }
            active_last = i;
        }
        if !(1..15).contains(&active_last) {
            return Err("curve_err_temps");
        }
        if up[active_last..].iter().any(|v| *v != 255)
            || down[active_last + 1..].iter().any(|v| *v != 255)
        {
            return Err("curve_err_temps");
        }
        if up[..active_last]
            .windows(2)
            .any(|w| w[1] < w[0] + MIN_POINT_GAP_C)
            || up[0] == 0
            || up[..active_last].iter().any(|v| *v > 100)
        {
            return Err("curve_err_temps");
        }
        if up[active_last - 1] > max_temp {
            return Err(err);
        }
        if duty.iter().any(|d| d % 2 != 0) {
            return Err("curve_err_range");
        }
        let pct: Vec<u8> = duty.iter().map(|d| d / 2).collect();
        if pct[..=active_last]
            .iter()
            .any(|p| *p < MIN_DUTY_PCT || *p > 100)
            || pct[..=active_last].windows(2).any(|w| w[1] < w[0])
            || pct[active_last + 1..].iter().any(|p| *p != END_DUTY_PCT)
        {
            return Err("curve_err_range");
        }
        if pct[active_last] != END_DUTY_PCT {
            return Err("curve_err_endpoint_duty");
        }
        if pct[0] != ANCHOR_DUTY_PCT {
            return Err("curve_err_anchor");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CPU_TEMPS: [u8; 6] = [48, 55, 62, 70, 80, 90];
    const GPU_TEMPS: [u8; 6] = [48, 55, 62, 70, 80, 85];

    #[test]
    fn generates_monotonic_valid_shape() {
        let cpu = [25, 30, 40, 60, 80, 100];
        let gpu = [25, 28, 38, 58, 78, 100];
        let t = build_native_curve(&CPU_TEMPS, &GPU_TEMPS, &cpu, &gpu, 2).unwrap();
        assert_eq!(t[0], 55);
        assert_eq!(t[4], 90);
        assert_eq!(t[5], 255);
        assert_eq!(t[0x10], 0);
        assert_eq!(t[0x11], 53);
        assert_eq!(t[0x20], 50);
        assert_eq!(t[0x25], 200);
        assert_eq!(t[0x30], 55);
        assert_eq!(t[0x34], 85);
        assert_eq!(t[0x50], 50);
        assert!(validate_native_endpoint(&t).is_ok());
    }

    #[test]
    fn enforces_anchor_minimum_duty_and_mandatory_endpoint() {
        let gpu_ok = [25, 28, 38, 58, 78, 100];
        assert_eq!(
            validate_productive_curves(&[24, 30, 40, 60, 80, 100], &gpu_ok),
            Err("curve_err_min_duty")
        );
        assert_eq!(
            validate_productive_curves(&[30, 35, 45, 60, 80, 100], &gpu_ok),
            Err("curve_err_anchor")
        );
        assert_eq!(
            validate_productive_curves(&[25, 30, 40, 60, 80, 90], &gpu_ok),
            Err("curve_err_endpoint_duty")
        );
        assert_eq!(
            validate_productive_curves(&[25, 30, 40, 60, 80, 100], &[25, 28, 38, 58, 78, 99]),
            Err("curve_err_endpoint_duty")
        );
        assert_eq!(
            validate_temps(&[47, 55, 62, 70, 80, 90]),
            Err("curve_err_anchor")
        );
    }

    #[test]
    fn enforces_cpu_90_and_gpu_85_endpoint_temperature_limits() {
        let cpu = [25, 30, 40, 60, 80, 100];
        let gpu = [25, 28, 38, 58, 78, 100];
        assert!(validate_cpu_temps(&CPU_TEMPS).is_ok());
        assert!(validate_gpu_temps(&GPU_TEMPS).is_ok());
        assert_eq!(
            validate_cpu_temps(&[48, 55, 62, 70, 80, 91]),
            Err("curve_err_endpoint_temp")
        );
        assert_eq!(
            validate_gpu_temps(&[48, 55, 62, 70, 80, 86]),
            Err("curve_err_gpu_endpoint_temp")
        );
        // A shared 90 °C endpoint is valid for CPU but not for GPU.
        assert_eq!(
            validate_gpu_temps(&CPU_TEMPS),
            Err("curve_err_gpu_endpoint_temp")
        );
        assert!(build_native_curve(&CPU_TEMPS, &GPU_TEMPS, &cpu, &gpu, 2).is_ok());
        assert!(
            build_native_curve(
                &[48, 55, 62, 70, 80, 84],
                &[48, 55, 62, 70, 80, 84],
                &cpu,
                &gpu,
                2
            )
            .is_ok()
        );
        assert_eq!(
            build_native_curve(&CPU_TEMPS, &CPU_TEMPS, &cpu, &gpu, 2),
            Err("curve_err_gpu_endpoint_temp")
        );
    }

    #[test]
    fn rejects_raw_table_endpoint_tampering() {
        let cpu = [25, 30, 40, 60, 80, 100];
        let gpu = [25, 28, 38, 58, 78, 100];
        let t = build_native_curve(&CPU_TEMPS, &GPU_TEMPS, &cpu, &gpu, 2).unwrap();
        let mut bad = t;
        bad[0x25] = 198; // last CPU duty 99%
        assert_eq!(
            validate_native_endpoint(&bad),
            Err("curve_err_endpoint_duty")
        );
        let mut bad = t;
        bad[0x55] = 198; // last GPU duty 99%
        assert_eq!(
            validate_native_endpoint(&bad),
            Err("curve_err_endpoint_duty")
        );
        let mut bad = t;
        bad[4] = 91; // CPU endpoint temp > 90
        assert_eq!(
            validate_native_endpoint(&bad),
            Err("curve_err_endpoint_temp")
        );
        let mut bad = t;
        bad[0x34] = 86; // GPU endpoint temp > 85
        assert_eq!(
            validate_native_endpoint(&bad),
            Err("curve_err_gpu_endpoint_temp")
        );
        let mut bad = t;
        bad[0x20] = 52; // first duty no longer 25%
        assert_eq!(validate_native_endpoint(&bad), Err("curve_err_anchor"));
    }

    type CurveCase = ([u8; 6], [u8; 6], [u8; 6], [u8; 6]);

    #[test]
    fn test_profiles_are_valid_and_build() {
        let cases: [CurveCase; 3] = [
            (
                CPU_TEMPS,
                GPU_TEMPS,
                [25, 28, 32, 40, 55, 100],
                [25, 27, 30, 38, 52, 100],
            ),
            (
                CPU_TEMPS,
                GPU_TEMPS,
                [25, 30, 38, 50, 68, 100],
                [25, 28, 35, 47, 65, 100],
            ),
            (
                [48, 56, 64, 72, 80, 90],
                [48, 56, 64, 72, 80, 85],
                [25, 40, 55, 70, 85, 100],
                [25, 38, 52, 68, 82, 100],
            ),
        ];
        for (cpu_temps, gpu_temps, cpu, gpu) in cases {
            assert!(validate_cpu_temps(&cpu_temps).is_ok());
            assert!(validate_gpu_temps(&gpu_temps).is_ok());
            assert!(validate_productive_curves(&cpu, &gpu).is_ok());
            let t = build_native_curve(&cpu_temps, &gpu_temps, &cpu, &gpu, 2).unwrap();
            assert!(validate_native_endpoint(&t).is_ok());
            let parsed = parse_hex_table(&hex_table(&t)).unwrap();
            assert_eq!(parsed, t);
            let decoded = decode_native_curve(&t).unwrap();
            assert_eq!(decoded.temps, [cpu_temps, gpu_temps]);
            assert_eq!(decoded.curves, [cpu, gpu]);
            assert_eq!(decoded.hysteresis_down, 2);
        }
    }

    #[test]
    fn decode_rejects_noncanonical_or_tampered_tables() {
        let cpu = [25, 30, 40, 60, 80, 100];
        let gpu = [25, 28, 38, 58, 78, 100];
        let t = build_native_curve(&CPU_TEMPS, &GPU_TEMPS, &cpu, &gpu, 2).unwrap();
        let mut wrong_exit = t;
        wrong_exit[0x11] = 99;
        assert!(decode_native_curve(&wrong_exit).is_err());
        let mut wrong_pad = t;
        wrong_pad[0x27] = 100;
        assert!(decode_native_curve(&wrong_pad).is_err());
        assert!(parse_hex_table("zz").is_err());
    }
}
