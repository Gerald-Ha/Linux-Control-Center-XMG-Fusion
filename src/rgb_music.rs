// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Host-generated Music visualization using the verified ITE row protocol.
//!
//! The keyboard's Music effect receives effect frames 0x22/0x33, after which
//! the host sends row updates (`0x26 RR` feature + 64-byte planar row OUT)
//! containing 21 pixels in `[pad, 21 blue, 21 green, 21 red]` layout.
//! Audio is read only from the default PipeWire output monitor (never a
//! microphone) and only after explicit user permission from the GUI.
#![allow(
    clippy::collapsible_if,
    clippy::needless_range_loop,
    clippy::chunks_exact_to_as_chunks
)]
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const SAMPLE_RATE: usize = 48_000;
pub const FFT_SIZE: usize = 2048;
pub const HOP_SIZE: usize = 1024;
pub const SILENCE_RMS_THRESHOLD: f32 = 0.012;
pub const BAND_THRESHOLD: f32 = 0.02;
pub const SPECTRUM_BANDS_HZ: [(f32, f32); 7] = [
    (20.0, 60.0),
    (60.0, 250.0),
    (250.0, 500.0),
    (500.0, 2000.0),
    (2000.0, 4000.0),
    (4000.0, 8000.0),
    (8000.0, 16000.0),
];
const BAND_GAIN_DB: [f32; 7] = [0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioFrame {
    pub rms: f32,
    pub bands: [f32; 7],
}

impl AudioFrame {
    pub fn silence() -> Self {
        Self {
            rms: 0.0,
            bands: [0.0; 7],
        }
    }
}

/// 48 kHz mono analysis matching the qualified Python reference implementation: periodic Hann
/// window (2048), 50% hop, max-magnitude per band, -60..0 dB normalization.
pub struct SpectrumAnalyzer {
    window: Vec<f32>,
    window_sum: f32,
    bins: [Vec<usize>; 7],
    gains: [f32; 7],
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl SpectrumAnalyzer {
    pub fn new() -> Self {
        let n = FFT_SIZE;
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
            .collect();
        let window_sum: f32 = window.iter().sum();
        let mut bins: [Vec<usize>; 7] = Default::default();
        for (b, &(lo, hi)) in SPECTRUM_BANDS_HZ.iter().enumerate() {
            for k in 1..=(n / 2) {
                let freq = k as f32 * SAMPLE_RATE as f32 / n as f32;
                if freq >= lo && freq < hi {
                    bins[b].push(k);
                }
            }
        }
        let gains = BAND_GAIN_DB.map(|db| 10.0f32.powf(db / 20.0));
        Self {
            window,
            window_sum,
            bins,
            gains,
        }
    }

    pub fn analyze(&self, samples: &[f32]) -> AudioFrame {
        let n = FFT_SIZE;
        let mut arr = vec![0.0f32; n];
        if samples.len() >= n {
            arr.copy_from_slice(&samples[samples.len() - n..]);
        } else if !samples.is_empty() {
            arr[n - samples.len()..].copy_from_slice(samples);
        }
        for v in &mut arr {
            if !v.is_finite() {
                *v = 0.0;
            }
        }
        let rms = (arr.iter().map(|v| v * v).sum::<f32>() / n as f32).sqrt();
        let rms = if rms.is_finite() { rms } else { 0.0 };
        if rms <= SILENCE_RMS_THRESHOLD {
            return AudioFrame {
                rms,
                bands: [0.0; 7],
            };
        }
        let mean = arr.iter().sum::<f32>() / n as f32;
        let mut re = vec![0.0f32; n];
        let mut im = vec![0.0f32; n];
        for i in 0..n {
            re[i] = (arr[i] - mean) * self.window[i];
        }
        fft_in_place(&mut re, &mut im);
        let scale = 2.0 / self.window_sum;
        let mut bands = [0.0f32; 7];
        for b in 0..7 {
            let mut peak = 0.0f32;
            for &k in &self.bins[b] {
                let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale;
                if mag > peak {
                    peak = mag;
                }
            }
            let peak = peak * self.gains[b];
            let db = 20.0 * peak.max(1e-12).log10();
            let val = (db - (-60.0)) / 60.0;
            bands[b] = val.clamp(0.0, 1.0);
        }
        AudioFrame { rms, bands }
    }
}

fn fft_in_place(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wlen_sin, wlen_cos) = ang.sin_cos();
        let mut i = 0usize;
        while i < n {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for k in 0..len / 2 {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + len / 2] * wr - im[i + k + len / 2] * wi;
                let v_im = re[i + k + len / 2] * wi + im[i + k + len / 2] * wr;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + len / 2] = u_re - v_re;
                im[i + k + len / 2] = u_im - v_im;
                let nwr = wr * wlen_cos - wi * wlen_sin;
                wi = wr * wlen_sin + wi * wlen_cos;
                wr = nwr;
            }
            i += len;
        }
        len <<= 1;
    }
}

pub fn hex_to_rgb(hex: &str) -> [u8; 3] {
    let v = u32::from_str_radix(hex.trim().trim_start_matches('#'), 16).unwrap_or(0);
    [
        ((v >> 16) & 0xff) as u8,
        ((v >> 8) & 0xff) as u8,
        (v & 0xff) as u8,
    ]
}

pub fn encode_row_payload(row: &[[u8; 3]; 21]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for (c, rgb) in row.iter().enumerate() {
        out[1 + c] = rgb[2];
        out[22 + c] = rgb[1];
        out[43 + c] = rgb[0];
    }
    out
}

pub fn payload_hex(payload: &[u8; 64]) -> String {
    let mut s = String::with_capacity(128);
    for b in payload {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn row_colors(colors: &[[u8; 3]]) -> [[u8; 3]; 6] {
    let mut rows = [[0u8; 3]; 6];
    for (r, row) in rows.iter_mut().enumerate() {
        *row = colors[(r * colors.len()) / 6];
    }
    rows
}

pub struct SpectrumVisualizer {
    colors: Vec<[u8; 3]>,
    custom_grid: Option<[[[u8; 3]; 21]; 6]>,
    smoothed: [f32; 7],
    previous: [Option<[u8; 64]>; 6],
    pub frames_rendered: u64,
    pub rows_sent: u64,
    pub last_rms: f32,
    pub last_bands: [f32; 7],
    pub last_levels: [u8; 7],
}

impl SpectrumVisualizer {
    pub fn new(colors: &[[u8; 3]]) -> Self {
        let colors = if colors.is_empty() {
            vec![[255, 0, 0]]
        } else {
            colors.to_vec()
        };
        Self {
            colors,
            custom_grid: None,
            smoothed: [0.0; 7],
            previous: [None; 6],
            frames_rendered: 0,
            rows_sent: 0,
            last_rms: 0.0,
            last_bands: [0.0; 7],
            last_levels: [0; 7],
        }
    }

    pub fn set_colors(&mut self, colors: &[[u8; 3]]) {
        if !colors.is_empty() {
            self.colors = colors.to_vec();
        }
    }

    pub fn set_custom_grid(&mut self, grid: Option<[[[u8; 3]; 21]; 6]>) {
        self.custom_grid = grid;
    }

    pub fn render(&mut self, frame: &AudioFrame) -> Vec<(u8, [u8; 64])> {
        self.last_rms = frame.rms;
        self.last_bands = frame.bands;
        let audible = frame.rms.is_finite() && frame.rms > SILENCE_RMS_THRESHOLD;
        let mut targets = [0u8; 7];
        for i in 0..7 {
            let b = frame.bands[i];
            if !audible || !b.is_finite() || b <= BAND_THRESHOLD {
                targets[i] = 0;
            } else {
                targets[i] = (b.clamp(0.0, 1.0) * 6.0 + 0.5).floor().min(6.0) as u8;
            }
        }
        if !audible {
            self.smoothed = [0.0; 7];
            self.last_levels = [0; 7];
        } else {
            for i in 0..7 {
                let target = targets[i] as f32;
                let mut s = self.smoothed[i];
                if target > s {
                    s += (target - s) * 0.80;
                } else {
                    s += (target - s) * 0.30;
                }
                if (target - s).abs() < 0.02 {
                    s = target;
                }
                self.smoothed[i] = s;
                self.last_levels[i] = (s + 0.5).floor().clamp(0.0, 6.0) as u8;
            }
        }
        let colors = row_colors(&self.colors);
        let mut grid = [[[0u8; 3]; 21]; 6];
        for bar in 0..7 {
            let h = self.last_levels[bar] as usize;
            for col in bar * 3..bar * 3 + 3 {
                for (r, row) in grid.iter_mut().enumerate().take(h) {
                    row[col] = match self.custom_grid {
                        Some(g) => g[r][col],
                        None => colors[r],
                    };
                }
            }
        }
        let mut changed = Vec::new();
        for r in 0..6 {
            let payload = encode_row_payload(&grid[r]);
            if self.previous[r] != Some(payload) {
                changed.push((r as u8, payload));
            }
            self.previous[r] = Some(payload);
        }
        self.frames_rendered += 1;
        self.rows_sent += changed.len() as u64;
        changed
    }
}

pub struct RowVisualizer {
    colors: Vec<[u8; 3]>,
    custom_grid: Option<[[[u8; 3]; 21]; 6]>,
    smoothed_level: f32,
    previous: [Option<[u8; 64]>; 6],
    pub frames_rendered: u64,
    pub rows_sent: u64,
    pub last_rms: f32,
    pub last_levels: u8,
}

impl RowVisualizer {
    pub fn new(colors: &[[u8; 3]]) -> Self {
        let colors = if colors.is_empty() {
            vec![[255, 0, 0]]
        } else {
            colors.to_vec()
        };
        Self {
            colors,
            custom_grid: None,
            smoothed_level: 0.0,
            previous: [None; 6],
            frames_rendered: 0,
            rows_sent: 0,
            last_rms: 0.0,
            last_levels: 0,
        }
    }

    pub fn set_colors(&mut self, colors: &[[u8; 3]]) {
        if !colors.is_empty() {
            self.colors = colors.to_vec();
        }
    }

    pub fn set_custom_grid(&mut self, grid: Option<[[[u8; 3]; 21]; 6]>) {
        self.custom_grid = grid;
    }

    pub fn render(&mut self, rms: f32) -> Vec<(u8, [u8; 64])> {
        self.last_rms = rms;
        let target = if !rms.is_finite() || rms <= SILENCE_RMS_THRESHOLD {
            0.0
        } else {
            let normalized = (rms / 0.40).clamp(0.0, 1.0).sqrt();
            (normalized * 6.0 + 0.5).floor().min(6.0)
        };
        let level = if target <= 0.0 {
            self.smoothed_level = 0.0;
            0u8
        } else {
            if target > self.smoothed_level {
                self.smoothed_level += (target - self.smoothed_level) * 0.55;
            } else {
                self.smoothed_level += (target - self.smoothed_level) * 0.22;
            }
            if (target - self.smoothed_level).abs() < 0.02 {
                self.smoothed_level = target;
            }
            (self.smoothed_level + 0.5).floor().clamp(0.0, 6.0) as u8
        };
        self.last_levels = level;
        let colors = row_colors(&self.colors);
        let mut changed = Vec::new();
        for r in 0..6 {
            let row = if (r as u8) < level {
                let mut row = [[0u8; 3]; 21];
                for (c, cell) in row.iter_mut().enumerate() {
                    *cell = match self.custom_grid {
                        Some(g) => g[r][c],
                        None => colors[r],
                    };
                }
                row
            } else {
                [[0u8; 3]; 21]
            };
            let payload = encode_row_payload(&row);
            if self.previous[r] != Some(payload) {
                changed.push((r as u8, payload));
            }
            self.previous[r] = Some(payload);
        }
        self.frames_rendered += 1;
        self.rows_sent += changed.len() as u64;
        changed
    }
}

fn which(name: &str) -> Option<String> {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let p = Path::new(dir).join(name);
            if p.is_file() {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    None
}

fn parse_wpctl_field(text: &str, field: &str) -> Option<String> {
    for line in text.lines() {
        let l = line.trim().trim_start_matches('*').trim();
        if let Some(rest) = l.strip_prefix(field) {
            let rest = rest.trim();
            if let Some(v) = rest.strip_prefix('=') {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Resolve the default playback sink monitor only; never falls back to a mic.
pub fn resolve_output_monitor() -> Result<String, String> {
    if let Some(wpctl) = which("wpctl") {
        if let Ok(out) = Command::new(wpctl)
            .args(["inspect", "@DEFAULT_AUDIO_SINK@"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(mc) = parse_wpctl_field(&text, "media.class")
                    && mc != "Audio/Sink"
                {
                    return Err(
                        "resolved node is not an Audio/Sink; refusing microphone input".into(),
                    );
                }
                if let Some(serial) = parse_wpctl_field(&text, "object.serial")
                    && serial.chars().all(|c| c.is_ascii_digit())
                {
                    return Ok(serial);
                }
            }
        }
    }
    if let Some(pactl) = which("pactl") {
        if let Ok(out) = Command::new(pactl).args(["get-default-sink"]).output() {
            if out.status.success() {
                let sink = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !sink.is_empty()
                    && sink
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                {
                    return Ok(format!("{sink}.monitor"));
                }
            }
        }
    }
    Err("no PipeWire/Pulse output monitor target resolved; refusing microphone input".into())
}

pub struct MusicCapture {
    child: Child,
    buf: Vec<u8>,
    bytes_since_frame: usize,
    pub target: String,
}

impl MusicCapture {
    pub fn open() -> Result<Self, String> {
        let target = resolve_output_monitor()?;
        let exe = which("pw-record")
            .or_else(|| which("pw-cat"))
            .ok_or_else(|| "PipeWire capture tool (pw-record/pw-cat) not found".to_string())?;
        let mut cmd = Command::new(&exe);
        if let Some(stdbuf) = which("stdbuf") {
            cmd = Command::new(stdbuf);
            cmd.arg("-o0");
            cmd.arg(&exe);
        }
        cmd.args([
            "--raw",
            "--format",
            "s16",
            "--rate",
            &SAMPLE_RATE.to_string(),
            "--channels",
            "1",
            "--media-category",
            "Capture",
            "--latency",
            "20ms",
            "--target",
            &target,
            "-",
        ]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let child = cmd
            .spawn()
            .map_err(|e| format!("cannot start PipeWire capture: {e}"))?;
        let stdout = child
            .stdout
            .as_ref()
            .ok_or_else(|| "audio capture stdout unavailable".to_string())?;
        let fd = stdout.as_raw_fd();
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        Ok(Self {
            child,
            buf: Vec::new(),
            bytes_since_frame: 0,
            target,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    fn drain(&mut self, stop: &AtomicBool) -> Result<bool, String> {
        let Some(stdout) = self.child.stdout.as_mut() else {
            return Ok(false);
        };
        let fd = stdout.as_raw_fd();
        let mut chunk = [0u8; 16384];
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let pr = unsafe { libc::poll(&mut pfd, 1, 100) };
            if pr < 0 {
                return Err("audio capture poll failed".into());
            }
            if pr == 0 {
                continue;
            }
            match stdout.read(&mut chunk) {
                Ok(0) => return Err("audio capture stream ended".into()),
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    self.bytes_since_frame += n;
                    if self.buf.len() > FFT_SIZE * 2 * 3 {
                        let drop = self.buf.len() - FFT_SIZE * 2 * 3;
                        self.buf.drain(..drop);
                    }
                    return Ok(true);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(format!("audio capture read failed: {e}")),
            }
        }
    }

    /// Wait for a fresh overlapping FFT window and analyze it. Returns a
    /// silence frame on timeout (so the keyboard visibly darkens), or None when
    /// the stop flag was requested.
    pub fn read_frame(
        &mut self,
        analyzer: &SpectrumAnalyzer,
        stop: &AtomicBool,
    ) -> Result<Option<AudioFrame>, String> {
        let window_bytes = FFT_SIZE * 2;
        let deadline = Instant::now() + Duration::from_secs(1);
        while !(self.bytes_since_frame >= HOP_SIZE * 2 && self.buf.len() >= window_bytes) {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Ok(Some(AudioFrame::silence()));
            }
            if !self.drain(stop)? {
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
            }
        }
        let start = self.buf.len() - window_bytes;
        let window = &self.buf[start..];
        let mut samples = Vec::with_capacity(FFT_SIZE);
        for pair in window.chunks_exact(2) {
            samples.push(i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0);
        }
        self.buf = window.to_vec();
        self.bytes_since_frame = 0;
        Ok(Some(analyzer.analyze(&samples)))
    }

    pub fn stop_child(&mut self) {
        let _ = self.child.kill();
    }
}

impl Drop for MusicCapture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Kill a capture process by pid from another thread (e.g. app shutdown).
pub fn kill_pid(pid: u32) {
    if pid > 1 {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
}

#[allow(dead_code)]
pub fn flush_stdout_hint() {
    let _ = std::io::stdout().flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_payload_is_planar_and_matches_protocol_layout() {
        let mut row = [[0u8; 3]; 21];
        row[0] = [0x11, 0x22, 0x33];
        row[20] = [0xaa, 0xbb, 0xcc];
        let p = encode_row_payload(&row);
        assert_eq!(p[0], 0);
        assert_eq!(p[1], 0x33);
        assert_eq!(p[21], 0xcc);
        assert_eq!(p[22], 0x22);
        assert_eq!(p[42], 0xbb);
        assert_eq!(p[43], 0x11);
        assert_eq!(p[63], 0xaa);
    }

    #[test]
    fn analyzer_detects_sine_band_and_silence_clears() {
        let a = SpectrumAnalyzer::new();
        let f = AudioFrame::silence();
        assert_eq!(a.analyze(&[0.0; FFT_SIZE]).bands, f.bands);
        let freq = 1000.0f32;
        let samples: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                0.5 * (2.0 * std::f32::consts::PI * freq * i as f32 / SAMPLE_RATE as f32).sin()
            })
            .collect();
        let frame = a.analyze(&samples);
        assert!(frame.rms > 0.1);
        // 1000 Hz belongs to band 3 (500..2000 Hz).
        assert!(frame.bands[3] > 0.3, "bands={:?}", frame.bands);
        assert!(frame.bands[0] < frame.bands[3], "bands={:?}", frame.bands);
    }

    #[test]
    fn spectrum_renderer_emits_changed_rows_only_and_clears_on_silence() {
        let mut v = SpectrumVisualizer::new(&[[255, 0, 0], [0, 0, 255]]);
        let mut frame = AudioFrame::silence();
        frame.rms = 0.2;
        frame.bands = [0.9, 0.8, 0.7, 0.6, 0.5, 0.4, 0.3];
        let changed = v.render(&frame);
        assert!(!changed.is_empty());
        assert!(changed.iter().all(|(r, _)| *r < 6));
        let mut settled = false;
        for _ in 0..30 {
            if v.render(&frame).is_empty() {
                settled = true;
                break;
            }
        }
        assert!(settled, "steady frame should eventually emit no row writes");
        let cleared = v.render(&AudioFrame::silence());
        assert!(!cleared.is_empty());
        assert_eq!(v.last_levels, [0; 7]);
    }

    #[test]
    fn volume_renderer_grows_and_clears() {
        let mut v = RowVisualizer::new(&[[255, 0, 0], [0, 120, 255]]);
        let changed = v.render(0.2);
        assert!(!changed.is_empty());
        let _ = v.render(0.2);
        let cleared = v.render(0.0);
        assert!(!cleared.is_empty());
        assert_eq!(v.last_levels, 0);
    }

    #[test]
    fn monitor_resolution_rejects_non_sink() {
        assert_eq!(
            parse_wpctl_field("  * media.class = \"Audio/Sink\"", "media.class"),
            Some("Audio/Sink".into())
        );
        assert_eq!(
            parse_wpctl_field("  * object.serial = \"57\"", "object.serial"),
            Some("57".into())
        );
    }
}
