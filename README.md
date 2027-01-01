<p align="center">
  <img src="assets/linux-control-center-256.png" alt="Linux Control Center logo" width="112">
</p>

# Linux Control Center for XMG

**Native Linux hardware control for the XMG FUSION 15 (E24).**

> "I just wanted to set my laptop's battery charge limit on Linux. Things escalated a little." 💀

Linux Control Center for XMG (LCC) is an independent Rust application developed from reverse engineering the Windows XMG Control Center and validating the findings on physical hardware. The [research report](#research-and-development-methodology) documents the methods and findings for developers investigating similar notebook platforms.

**Version:** 5.1.22 · **Executable:** `lcc` · **Package:** `linux-control-center-xmg`

## Key Features

| Feature | Description |
| --- | --- |
| Firmware-level fan curves | Independent CPU and GPU temperature-based curves with hysteresis, executed autonomously by the embedded controller. |
| Fan Boost | Native maximum-cooling mode with restoration of the underlying cooling configuration. |
| Firmware automatic cooling | Controlled return to the manufacturer's automatic fan regulation. |
| Keyboard RGB | Individual key customization, native lighting effects, brightness, speed and direction where supported by the selected effect. |
| Music Equalizer | Audio-reactive keyboard lighting using native signal processing. |
| RGB inactivity timeout | Automatic lighting suspension and restoration during inactivity on supported GNOME sessions. |
| Battery charging profiles | High Capacity, Balanced and Eco through the firmware's profile interface. See [battery charging limitations](#known-limitations) for fixed percentage cutoffs. |
| CPU Turbo control | Enable or disable CPU Turbo through the supported Linux CPU interface. |
| Hardware monitoring | Actual temperatures, fan speeds, battery information and hardware control states, where available. |
| Suspend and hibernate | Lifecycle-aware hardware restoration and optional managed hibernation setup. |
| Profiles and persistence | Save hardware configurations independently of the graphical interface. |
| System tray | Background operation, quick controls and optional autostart. |
| Diagnostics | Hardware capability and operational status information. |
| Update notifications | Optional manual checks and periodic update checks; package installation remains separate. |
| Native interface | Rust and GPUI, without Electron or an embedded browser engine. English and German localization. |



## Screenshots

<table>
  <tr>
    <td align="center" width="50%">
      <a href="docs/screenshots/lcc-cooling.webp">
        <img src="docs/screenshots/lcc-cooling.webp" width="100%" alt="Cooling">
      </a>
      <b>Cooling</b>
    </td>
    <td align="center" width="50%">
      <a href="docs/screenshots/lcc-battery.webp">
        <img src="docs/screenshots/lcc-battery.webp" width="100%" alt="Battery Health">
      </a>
      <b>Battery Health</b>
    </td>
  </tr>
  <tr>
    <td align="center">
      <a href="docs/screenshots/lcc-keyboard1.webp">
        <img src="docs/screenshots/lcc-keyboard1.webp" width="100%" alt="Keyboard RGB">
      </a>
      <b>Keyboard RGB</b>
    </td>
    <td align="center">
      <a href="docs/screenshots/lcc-keyboard2.webp">
        <img src="docs/screenshots/lcc-keyboard2.webp" width="100%" alt="Per-Key RGB Customization">
      </a>
      <b>Per-Key RGB Customization</b>
    </td>
  </tr>
  <tr>
    <td align="center">
      <a href="docs/screenshots/lcc-settings.webp">
        <img src="docs/screenshots/lcc-settings.webp" width="100%" alt="Settings">
      </a>
      <b>Settings</b>
    </td>
    <td align="center">
      <a href="docs/screenshots/lcc-system-tray.webp">
        <img src="docs/screenshots/lcc-system-tray.webp" width="100%" alt="System Tray">
      </a>
      <b>System Tray</b>
    </td>
  </tr>
</table>

<p align="center">
  <i>Click on any screenshot to view it in full resolution.</i>
</p>



## Application Overview

| Page | Functionality |
| --- | --- |
| Overview | Device identity, temperatures, fan RPM, battery, CPU/GPU usage and bounded live charts. |
| Cooling | Firmware Automatic, qualified cooling presets, custom fan curves, Fan Boost and confirmed hardware state. |
| Keyboard RGB | German ISO reference layout with 102 keys, lighting effects, Music visualization and JSON profile import/export. |
| Battery Health | High Capacity, Balanced and Eco; temporary selection until explicit Apply. |
| Performance | CPU telemetry and CPU Turbo control. |
| Profiles | Create, duplicate, rename, edit, delete and apply profiles; distinguish saved and applied state. |
| Settings | Language, temperature units, autostart, tray, restoration options, hibernation, consent and software updates. |
| Diagnostics | Hardware fingerprint, read-only status, capability matrix, logs and JSON export. |

### Desktop integration

The application uses native StatusNotifierItem and D-Bus menu integration, including GNOME AppIndicator support on Wayland. The tray displays confirmed cooling and charging states and provides quick access to Fan Boost, subject to the same authorization and safety checks as the main window. Suspend and hibernate actions depend on system availability.

Start at login, minimize to tray and close to tray are configurable. If no tray host is available, the window remains accessible. The desktop application ID is `linux-control-center-xmg`.

### Keyboard lighting and persistence

An explicitly applied RGB configuration is stored in a protected system snapshot for restoration at boot and after suspend or hibernate. This is software-managed persistence, not keyboard NVRAM programming.

On supported GNOME sessions, the optional inactivity timeout uses event-driven Mutter IdleMonitor D-Bus watches rather than continuous polling. Available intervals range from 30 seconds to 30 minutes; the default is Off. Temporary inactivity-related changes do not overwrite saved lighting profiles or the persistent snapshot. Manual lighting-off remains off, and an active Music session is exempt.

Music visualization requires explicit activation. Closing to tray preserves the active session; quitting restores the previous non-Music effect. Audio capture is not started automatically at boot or resume.

### Software updates

The Update Center reports available, critical or blocked updates through the sidebar and Settings → About. Checks run at startup, every 12 hours (including tray operation), and on manual request. Results are held in memory. Update checks neither install packages nor participate in hardware control.

## Hardware Compatibility

Hardware compatibility is evaluated at the platform and component level. A shared notebook chassis, motherboard family or controller identifier alone does not establish compatibility with undocumented firmware interfaces.

### Physically validated reference platform

| Component | Reference configuration |
| --- | --- |
| Notebook | XMG FUSION 15 (E24) |
| Product identifier | XFU15E24 |
| Motherboard | GM5IXxA |
| BIOS | N.1.07A08 |
| Embedded controller firmware | 1.23 |
| CPU | Intel Core i9-14900HX |
| GPU | NVIDIA GeForce RTX 4070 Laptop GPU |
| Keyboard | German ISO, ITE USB HID controller (048d:600b) |
| Linux environment | Ubuntu 26.04.1 LTS, kernel 7.0.0-48-generic |

This configuration is the reference for the physical research and validation described in the project documentation. It does not imply qualification of every BIOS revision, keyboard layout, Linux distribution or related notebook model.

LCC distinguishes verified hardware capabilities from unverified and experimental ones. Unsupported platform-specific operations are restricted rather than enabled on the basis of assumed compatibility. Standard Linux functionality and individually recognized components are evaluated separately.

On unknown or experimental platforms, installation is separated from hardware activation: unqualified EC kernel modules and associated control services are not activated. Component-level experimental testing requires explicit consent and is limited to the current boot; it does not establish full platform compatibility.

### XMG NEO 15 (E20)

LCC is validated for the XMG FUSION 15 (E24) only. If you own an **XMG NEO 15 (E20)**, use [XMG Control Center for Linux](https://github.com/Darayavaush-84/XMG-Control-Center-Linux), an independent project for that platform. Do not run both tools on the same embedded controller.

## Installation

### Debian package

The project includes Debian packaging for amd64. The package integrates the application, privileged helper, system services and applicable DKMS kernel modules.

For a prebuilt `.deb`, use the command below from the download directory. To create the package yourself, see [Build from source](#build-from-source).

```bash
sudo apt install ./linux-control-center-xmg_5.1.22_amd64.deb
```

Use the filename corresponding to the package you downloaded.

Launch Linux Control Center from the desktop application menu or run:

```bash
lcc
```

Kernel module compilation requires the appropriate kernel headers and build dependencies. Systems enforcing Secure Boot may require module signing and key enrollment. Do not disable Secure Boot solely to install LCC without considering the security implications.

The reference installation environment is Ubuntu. Other distributions and kernel configurations have not been comprehensively qualified.

### Build from source

The repository includes a Debian package build script. A Rust toolchain, C build tools, Python tooling, Debian packaging utilities and the appropriate system build dependencies are required. The script runs Cargo offline, so fetch the locked dependencies first on a fresh setup.

From the repository root:

```bash
cargo fetch --locked
bash packaging/build-deb.sh
```

The generated package is placed in `packaging/out/`. Building the package does not require running the build script as root.

```bash
sudo apt install ./packaging/out/linux-control-center-xmg_5.1.22_amd64.deb
```

The repository includes the required project-owned kernel, Python runtime, RGB and shared-header sources. Rust dependencies are locked in `Cargo.lock`; external system build dependencies are still required. The package installs the applicable DKMS modules, systemd services, udev and Polkit rules, protected RGB runtime and desktop assets.

See [Packaging](packaging/README.md) and [Runtime](runtime/README.md) for additional implementation and packaging information.

### Removal

```bash
sudo apt remove linux-control-center-xmg
```

To remove package-managed system configuration as well:

```bash
sudo apt purge linux-control-center-xmg
```

The package includes lifecycle-aware removal procedures for controlled hardware shutdown and cleanup of its own system integration. User configuration is separate from package-managed system state. Existing unrelated swap and hibernation configuration must not be treated as LCC-owned resources.

Removal is designed to stop hardware control, verify Firmware Automatic and High Capacity/IDLE on the qualified platform, unload modules without force and safely roll back only LCC-managed hibernation configuration. Purging removes package-managed system state but preserves user profiles. If safe cleanup cannot be established, the removal path is designed to fail closed.

### Optional hibernation setup

Installation does not create swap or enable hibernation automatically. Settings provides an optional managed `/swap.hibernate` setup with explicit confirmation, dynamic size recommendations, free-space and RAM bounds, and a warning when selecting a smaller size than recommended. The backend revalidates the requested configuration. Removal uses the managed rollback path for the swap file, fstab entry and resume configuration, including restoration of the original initrd where applicable. Existing unrelated swap and resume configuration are preserved.

## Hardware Architecture

LCC is not a graphical application that directly and unrestrictedly writes embedded controller registers. Hardware control is separated into distinct layers, with validation and authorization at the appropriate boundaries.

```mermaid
flowchart TD
    GUI[Native Rust / GPUI interface]
    AUTH[Authorization and privileged helper]
    SERVICE[Hardware lifecycle service]
    FAN[xmg_fan_lifecycle kernel module]
    BAT[xmg_battery_lifecycle kernel module]
    EC[Embedded controller / firmware]
    RGB[Validated RGB backend]
    HID[ITE USB HID keyboard controller]
    SYS[Linux system interfaces]
    GUI --> AUTH
    AUTH --> SERVICE
    SERVICE --> FAN
    SERVICE --> BAT
    FAN --> EC
    BAT --> EC
    AUTH --> RGB
    RGB --> HID
    GUI -->|Telemetry and system state| SYS
```

This diagram shows the principal control layers rather than every IPC route or lifecycle hook.

The GUI runs unprivileged. Explicit hardware actions use the narrow allowlisted helper through Polkit authorization. The first hardware write without valid version-bound consent opens a confirmation dialog; approval resumes the requested operation once after rechecking prerequisites, while rejection performs no hardware write. The two EC lifecycle modules, `xmg_fan_lifecycle` and `xmg_battery_lifecycle`, perform no EC writes merely by being loaded. RGB access uses a protected backend; inactivity-related operations reuse a restricted socket on the existing lifecycle service.

### Autonomous firmware-level cooling

Custom fan curves are validated and transferred to the embedded controller. The controller then performs temperature-dependent regulation, including the configured hysteresis, without requiring the GUI to calculate and transmit PWM values continuously.

The fan lifecycle kernel module manages controlled EC access, ownership transitions, configuration validation, readback verification, watchdog handling and thermal protection. Firmware-controlled automatic cooling remains the recovery path for supported failure conditions.

Separating curve execution and safety-critical control from the graphical interface means that closing or crashing the GUI does not by itself terminate firmware-level fan regulation. The kernel module and lifecycle service remain responsible for their respective control and recovery functions.

### Hardware lifecycle management

Successful hardware communication is only the starting point of reliable hardware control. A command that works once under normal conditions is not sufficient evidence for production integration.

The lifecycle architecture addresses:

- Initialization, termination and transitions between firmware and software control.
- Configuration validation, ownership management and hardware readback.
- Suspend, hibernate and subsequent resume.
- Persistence and controlled restoration of hardware settings.
- Interactions between cooling, Fan Boost and battery profile control.
- Service interruptions, watchdog expiry and controlled recovery.
- Thermal protection and restoration of firmware-controlled cooling.

These mechanisms reduce specific risks identified during research. They do not constitute an absolute guarantee against hardware, firmware or kernel failures.

## Research and Development Methodology

LCC was developed using a research-first, evidence-driven engineering approach, combining reverse engineering, comparative software analysis, controlled experiments and physical hardware validation.

The initial research involved reverse engineering the official XMG Control Center for Windows, alongside a comparative analysis of the TUXEDO Control Center and its associated Linux hardware interfaces.

The investigation followed hardware communication across application protocols, Windows services, native libraries, drivers, ACPI methods and embedded controller interfaces. Custom analysis tools and an instrumented QEMU/KVM Windows environment with synthetic ACPI and EC interfaces were used to investigate communication behavior under controlled conditions.

Virtual experiments were used to establish and refine hypotheses, not as substitutes for physical hardware validation. Relevant findings were independently evaluated on the reference XMG hardware before integration into production control paths.

The initial Python prototype served as a foundation for extensive hardware research and validation. The majority of the development effort focused on understanding hardware behavior and ensuring reliable operation across different operating conditions, power states and application lifecycle events.

The research covered EC register semantics, firmware ownership, autonomous fan tables, temperature hysteresis, native charging profiles, USB HID lighting protocols, hardware restoration and failure recovery. Incorrect hypotheses and unresolved behavior were documented alongside successful findings.

### Development principles

- Research before production implementation.
- Evidence-driven decisions rather than speculative hardware writes.
- Explicit separation of verified behavior, hypotheses and unresolved questions.
- Reuse of physically validated hardware communication paths.
- Predictable and verifiable hardware state transitions.
- Controlled recovery and safe fallback behavior.
- Automated regression testing alongside physical hardware validation.
- Minimal necessary architectural complexity and dependencies.
- Documented limitations rather than unsupported compatibility claims.

### Full research report

| Language | Published article | Repository copy |
| --- | --- | --- |
| English | [Read on gerald-hasani.com](https://gerald-hasani.com/research/xmg-fusion-e24-reverse-engineering-and-native-linux-hardware-control-center) | [Read the Markdown report](docs/XMG-Hardware-Research_EN.md) |
| Deutsch | [Auf gerald-hasani.com lesen](https://gerald-hasani.com/research/xmg-fusion-e24-reverse-engineering-and-native-linux-hardware-control-center/de) | [Markdown-Bericht lesen](docs/XMG-Hardware-Research_DE.md) |

## Resource Efficiency

The native interface is implemented in Rust using GPUI, without Electron, a WebView or an embedded browser engine. Firmware-level fan regulation avoids a continuous userspace PWM control loop.

### Measured resource consumption

The following measurements were recorded during a development resource audit on 25 December 2026 (versions 5.1.2–5.1.4) on the reference system.

| Component | Approximate PSS | CPU usage (one logical CPU = 100%) |
| --- | ---: | ---: |
| Main application, GUI visible | 91 MiB | 0.79% |
| Main application, tray mode | 18 MiB | 0.33% |
| Fan lifecycle service | 24 MiB | 0.10–0.12% |
| Combined, GUI visible | 115 MiB | 0.89–0.91% |
| Combined, tray mode | 42 MiB | 0.43–0.45% |

PSS (proportional set size) accounts for shared memory proportionally. The visible GUI's measured RSS was approximately 185–190 MiB. Combined values are approximate sums of the measured processes, not complete system-wide memory or kernel overhead.

### Persistent storage activity

During the observed normal-operation measurement windows, no persistent storage writes were attributed to the main application or fan lifecycle service by the monitored process accounting. No continuous LCC-related journal output was observed in those windows.

This is not a claim of zero disk writes under all conditions. Configuration changes, installation, hardware restoration events and other explicit operations may produce persistent writes. The measurements are specific to the tested environment and workload, not guaranteed maximum resource consumption or battery-life benchmarks.

## Known Limitations

- **Battery charging:** LCC exposes the native High Capacity, Balanced and Eco profiles. A reliable arbitrary percentage charge limit, including a fixed 80% cutoff, was not established. The research did not demonstrate a measurable profile-dependent charging-current or capacity limit across the observed charging range up to 100%. No battery-longevity improvement is claimed from those measurements.
- **Platform support:** Physical qualification is limited to the documented reference configuration. Other firmware versions and notebook platforms require independent validation.
- **Performance control:** CPU Turbo control is supported; GPU overclocking, undervolting, MUX switching and arbitrary power-limit manipulation are not part of the qualified feature set.
- **Keyboard lighting:** Lighting behavior and key mapping depend on the controller and keyboard layout. Persistent keyboard NVRAM programming is not implemented.
- **Desktop integration:** GNOME-specific inactivity and tray integration may differ under other desktop environments.
- **Hibernate:** Availability depends on system configuration, kernel support, swap, storage capacity and the resume mechanism. LCC-managed setup is not a universal hibernation solution.
- **Validation scope:** Controlled experiments and automated tests do not establish exhaustive coverage of every workload, failure combination or long-term operating condition.

## Repository Structure

```text
linux-control-center-xmg/
├── assets/       Application icons and graphical assets
├── debian/       Debian package metadata and maintainer scripts
├── docs/         Project documentation
├── helper/       Privileged hardware helper and update checker
├── packaging/    Build scripts, DKMS and system integration
├── resources/    Known hardware profiles
├── runtime/      Kernel modules, lifecycle services and hardware backends
├── src/          Rust application and native interface
├── tests/        Rust regression and integration tests
├── Cargo.toml
├── Cargo.lock
└── LICENSE
```

## Development and Tests

With the required toolchain and dependencies available, run from the repository root:

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
./target/release/lcc --help
```

For offline builds, fetch the locked dependencies beforehand and add `--offline` to the applicable Cargo commands. These commands are development checks, not a claim that every test passes in every environment.

Inspect the generated package without installing it:

```bash
dpkg-deb -I packaging/out/linux-control-center-xmg_5.1.22_amd64.deb
dpkg-deb -c packaging/out/linux-control-center-xmg_5.1.22_amd64.deb
```

The test coverage includes localization, UI state consistency, capability classification, consent, tray behavior, configuration migration, packaging, DKMS compilation, RGB bundle integrity, maintainer safety and hibernation handling. Hardware-dependent checks require their documented environment and must be distinguished from offline regression tests.

## Documentation

- [Packaging and installation internals](packaging/README.md)
- [Runtime and hardware lifecycle](runtime/README.md)

## Contributing

Contributions to hardware research, compatibility reporting, documentation, localization and implementation are welcome.

Hardware-specific changes should include the relevant platform and firmware identification, reproducible observations and a clear distinction between passive detection, software testing and physical validation. Similarity to another platform is not sufficient justification for enabling undocumented hardware writes.

Changes affecting EC ownership, thermal protection, watchdogs, authorization or lifecycle recovery require particular care. Existing safety boundaries should not be bypassed to make an unverified feature appear functional.

## License

Linux Control Center for XMG is licensed under the **GNU General Public License, version 2 or (at your option) any later version (GPL-2.0-or-later)**.

See [LICENSE](LICENSE) for the license text. Third-party dependencies and incorporated material remain subject to their respective licenses and notices.

## Author

Copyright © 2026 Gerald Hasani

- Website: [gerald-hasani.com](https://gerald-hasani.com/)
- GitHub: [Gerald-Ha](https://github.com/Gerald-Ha)
- Contact: [contact@gerald-hasani.com](mailto:contact@gerald-hasani.com)

## Disclaimer

Linux Control Center for XMG is an independent project and is not affiliated with, endorsed by or officially supported by XMG, Schenker Technologies or TUXEDO Computers. Product names are used to identify the relevant hardware and software.

Hardware control involves platform-specific risks. The documented validation and recovery mechanisms apply to the tested configurations and conditions; they do not eliminate every possible failure. The software is provided under the terms and warranty disclaimer of its license.

---

<p align="center">Made with ❤️ for the Linux Community</p>
