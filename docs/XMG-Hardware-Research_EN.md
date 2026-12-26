# XMG Hardware Research – From the Battery Charging Problem to Native Hardware Control under Linux

> "I just wanted to set my laptop's battery charge limit on Linux. Things escalated a little."

*A technical case study on reverse engineering, ACPI/EC protocols, virtual hardware, physical validation, and the creation of the Linux Control Center for XMG.*

**Classification note:** This is an independent research and open-source project. There is no connection to Schenker Technologies GmbH or the XMG brand. All hardware statements described here were validated exclusively on a specific device: an XMG FUSION (E24), SKU `XFU15E24`, mainboard `GM5IXxA`, BIOS `N.1.07A08` (06.11.2024), EC firmware `1.23`, under Ubuntu 26.04.1 LTS with kernel `7.0.0-48-generic`. Statements about other models, BIOS versions, or EC states cannot be derived without separate qualification.

---

## Executive Summary

At the beginning there was an everyday wish: a charge limit for the battery under Linux. However, the device had neither a suitable standard interface nor a bound driver that made the existing firmware functions accessible. The search for the right register turned into a complete reconstruction of the hardware communication:

- The Windows Control Center was examined across multiple abstraction layers: installer, .NET Native interface, local MQTT communication, Windows service, native DLL, kernel driver, and finally BIOS AML.
- The live ACPI tables of the device were captured read-only and evaluated with a custom AML parser. The actual `ECRR`/`ECRW` methods, their lack of range checking, and the EC register layout became visible.
- The original XMG Control Center was run unchanged in an isolated Windows 11 QEMU/KVM VM. A synthetic `INOU0000` ACPI device, a passive virtual EC, and adapted SMBIOS data made the software observable without patching the vendor binaries.
- In parallel, the TUXEDO Control Center along with `tuxedo-drivers`, the historical `tuxedo-keyboard`, and the upstream Linux driver `uniwill_laptop` were analyzed as comparative references. This revealed similarities in the Uniwill register space, but also fundamentally different architectures – especially regarding fan curves, battery profiles, and RGB.
- Tests on the notebook had to show step by step which hypotheses hold on the real firmware. Many approaches failed at first – due to ambiguous sensor values, wrong register assumptions, missing table bits, or firmware that immediately reverted write accesses without ownership.
- In the end, there was reliable native fan control with firmware-owned temperature regulation, a per-key ITE HID RGB backend, native charging profiles, CPU turbo control, suspend/resume/hibernate integration, and custom Linux kernel modules operating exclusively via allowlist.
- The originally desired freely selectable percentage charge limit could not be established on this device as a physically effective charge stop. It remains deliberately blocked. The production application instead offers the three native firmware charging profiles – with display of the actual state and without a percentage slider.

The technical core statement is: **Protocol knowledge alone is not enough. Only the combination of static analysis, dynamic trace observation, emulated firmware interface, controlled virtual hardware, minimal physical experiments, and independent recovery provides a reliable foundation for hardware control under Linux.**

---

## 1. Motivation and Initial Situation

My notebook with Intel Core i9-14900HX, NVIDIA RTX 4070, 32 logical CPUs, and a 6.4 Ah battery ran under Ubuntu 26.04. For many users, the expectation of a Linux device has become self-evident: brightness, fans, keyboard lighting, performance modes, and – especially during continuous AC operation – a gentle charge level for the battery.

The reality looked different:

- `/sys/class/power_supply/BAT0` offered neither `charge_control_start_threshold` nor `charge_control_end_threshold`, `charge_behaviour`, or `charge_type`.
- The `uniwill_laptop` module was installed but had no DMI alias for `SchenkerTechnologiesGmbH` + `GM5IXxA`. It knew `TUXEDO` + `GM5IXxA` as well as older Schenker boards `LAPQC71A/B`.
- The kernel module offered no write path for fan curves anyway; it is essentially a read-only `hwmon` driver.
- There was no `platform_profile` device, no `hwmon` fan channels for the two EC-controlled fans, and no keyboard LED class.
- The XMG Control Center for Windows existed, but the source code was not available; the responsible .NET service component was also method-obfuscated.

Thus, three questions arose early on:

1. **Which hardware interface does the vendor program actually use?** Does it talk directly to the EC, via WMI, via ACPI methods, via HID, or via multiple paths simultaneously?
2. **Which addresses and semantics are real, which are merely guessed from names or neighboring products?** A register name in a constant table does not prove that the firmware accepts a write access or how it interprets it.
3. **How can control be exercised safely under Linux without bypassing firmware protection mechanisms or putting a device into an unclear state?**

### 1.1 Procedure and Safety

During the investigation, I wanted to change as little as possible on the running system. Especially with fan control, a misinterpreted register can have immediate consequences.

Therefore, I first examined only the vendor files and the existing hardware state. The installer remained untouched, Windows drivers were not loaded in this first phase, and the firmware was not flashed. The first measurements were limited to read accesses.

For later write attempts, I defined the permitted registers and values in advance. Every attempt included a check of the initial state, a subsequent readback, an abort criterion, and an independent recovery path. The thermal protection functions, hardware throttling, and emergency shutdown remained active; existing firmware and watchdog limits were not raised or disabled.

Failed attempts were also kept in the archive. Raw data, kernel logs, state transitions, and checksums made it possible to review older assumptions later based on the measurements. Critical steps were additionally cross-checked.

### 1.2 Course of the Research Work

The investigation developed in several sections building on one another. New findings regularly led to re-examining earlier assumptions and revising already developed approaches.

| Research Section | Focus | Central Result |
|---|---|---|
| Inventory and static analysis | Examination of the Windows Control Center, the firmware package, and the ACPI tables | Reconstruction of the ECRR/ECRW call chain and identification of relevant EC registers |
| Comparative driver analysis and virtual test environment | Examination of the TUXEDO drivers and the Linux kernel, setup of an instrumented Windows VM with virtual EC | Understanding of ownership mechanisms, reconstruction of write sequences and the fan table format |
| Reconstruction of fan control | Examination of the table structure, temperature transitions, and firmware regulation | Native, autonomous fan regulation without periodic writes by the host |
| Keyboard lighting and HID communication | USB passthrough, analysis of Windows HID communication, and development of a native Linux backend | Reconstruction of the ITE protocol including individual key lighting, animations, and music mode |
| Hardware validation and recovery | Examination of reboot, shutdown, suspend, resume, and hibernate | Restoration of hardware states and validation of temperature-dependent fan regulation |
| Examination of battery charging profiles | Comparative current, voltage, and capacity measurements under different firmware charging profiles | Confirmation of the three native charging profiles; no evidence of an effective freely selectable charge limit |
| Development of the native application | Transfer of research results into kernel modules, hardware services, and a Rust/GPUI interface | Consolidation of the examined hardware functions in the Linux Control Center for XMG |
| System integration and packaging | DKMS, Debian packaging, system tray, hardware compatibility, resource measurements, and security mechanisms | Installable application with integrated hardware control, state monitoring, and recovery |

The individual sections did not proceed strictly linearly. In particular, the examination of fan control and battery charging profiles required repeated alternation between static analysis, virtual experiments, and measurements on the real device.
---

## 2. Initial Investigations and Technical Challenges

The first inventory was conducted exclusively read-only via `/sys`, `/proc`, `lsusb`, `dmidecode`, `modinfo`, and file analyses. The device identified itself as:

| Feature | Value |
|---|---|
| Manufacturer / Model | SchenkerTechnologiesGmbH / XMG FUSION (E24) |
| SKU | `XFU15E24` |
| Board | NB02 / `GM5IXxA` |
| BIOS | `N.1.07A08`, 06.11.2024 |
| EC Firmware | `1.23` |
| CPU | Intel Core i9-14900HX, 24 cores / 32 threads |
| GPU | NVIDIA RTX 4070 (discrete GPU) |
| ACPI Device | `INOU0000:00` present, no driver bound |
| ACPI-WMI | `ABBC0F6F`, `ABBC0F72` and other Microsoft ACPI-WMI blocks |
| USB | ITE `048d:600b`, two HID interfaces, vendor usage page `0xFF03` |
| Battery | `BAT0`, 6.4 Ah design capacity, Li-ion, no threshold attributes |
| Kernel | `7.0.0-48-generic` |

The investigation revealed several technical challenges:

- **Analysis of ACPI interfaces.** The ACPI tables of the running system were read out and examined with respect to the vendor-specific AML methods. Additionally, custom Python tools were created for targeted analysis of the AML namespace and EC register accesses.
- **Installer structure.** The Windows Control Center was delivered as an Inno Setup 6.3.0 package. The block and compression structure required a closer examination of the installer format and the development of a custom extraction tool.
- **Obfuscation of service logic.** Of 8,702 methods in the central hardware service component, 5,184 were replaced by an identical `throw new Exception("Runtime exception")` stub. The actual program logic could therefore only be partially inferred through static analysis.
- **Firmware package.** The included BIOS/EC update turned out to be an AMI AFU flasher with a high-entropy `@ROM` container. Direct extraction of the firmware via the usual UEFI analysis methods was not possible.
- **Contradictory register information.** The constants of the Windows Control Center, the AML implementation, and the existing Linux drivers did not agree in all points. Especially for `0x046B`, `0x07D0`, `0x07A6`, and the fan table, verification of the actual firmware behavior was necessary.

Static analysis alone could not answer these questions. The open points therefore formed the basis for the subsequent investigations in the virtual test environment and on the real device.

---

## 3. Reverse Engineering of the Windows Control Center: Architecture and Static Analysis

### 3.1 Overall Architecture

Static analysis of the Windows package revealed a multi-stage architecture that is surprisingly narrow at its core: The graphical interface does not communicate directly with the hardware but with a local MQTT broker; a Windows service in turn translates commands into IOCTLs to a kernel driver, which calls the BIOS AML methods via the ACPI evaluation interface.

```mermaid
flowchart TD
    UWP["UWP Interface<br/>.NET Native x64"] -->|"MQTT, TCP 13688"| BRIDGE["GCUBridge.exe<br/>MQTT Broker & Service Host"]
    BRIDGE -->|"MQTT"| SERVICE["GCUService.exe<br/>Hardware Service, partially protected"]
    SERVICE -->|"DLL Exports / DeviceIoControl"| DLL["ACPIDriverDll.dll<br/>Delphi/VCL, 4 MiB Buffer"]
    SERVICE -->|"direct IOCTLs"| DRV["UWACPIDriver.sys<br/>KMDF, ACPI\\INOU0000"]
    DLL --> DRV
    DRV -->|"ACPI Method Evaluation<br/>AeiC + 4CC"| AML["BIOS AML<br/>INOU0000: ECRR / ECRW / ..."]
    AML -->|"SystemMemory 0xFE410000 + Offset"| EC["Embedded Controller"]
    SERVICE -->|"HID / SetupAPI"| ITE["ITE 8291<br/>RGB Keyboard Controller 048d:600b"]
    BRIDGE -->|"UEFI Variables"| NVRAM["UniWillVariable / NVRAM"]
```

This chain was initially a reconstruction from static artifacts. Only the later VM instrumentation and live AML analysis turned it into a chain confirmed at multiple points.

### 3.2 Installer and Payload

The approximately 179 MB installer was based on Inno Setup 6.3.0. An initial attempt to extract the contained data using LZMA failed due to two peculiarities of the installer format:

1. The header block stream is encapsulated in 4096-byte chunks with CRC and its own compression flag; the LZMA properties are not where a generic unpacker expects them.
2. Files with the `CallInstructionOptimized` flag have been subjected to a relative offset transformation before packing, which must be reversed before the hash check.

After studying the public Inno Setup implementation and the 6.3.0 sources, a custom extractor was created. Verification was crucial: **All 95 extracted files matched the entries in the installer by SHA-1.** Only this integrity check made the payload trustworthy as a basis for analysis.

The most important findings:

- `GCUBridge.exe`: a non-obfuscated, managed .NET service with 196 methods, of which 157 have real IL. It binds an MQTT server on TCP port 13688, manages client IDs and credentials, starts and monitors `GCUService.exe`, and accesses the UEFI variable `UniWillVariable` via `UEFI_Firmware.dll`. In the `NVRAM_STRUCT` structure, `BatteryLimitation`, `ChargeMaximumLimit`, and `ChargeMinimumLimit` appear among others – however, their relationship to the EC registers remained unresolved, and they were never written.
- `GamingCenter3_Cross.dll`: 28.9 MB .NET Native AOT application. The included 158 MB PDB contained private symbol names for ViewModels and pages such as `Battery`, `Lighting`, `Performance`, `Fan_SettingsView`, and `SmartLightbar`.
- `GCUService.exe`: 14.4 MB, 8,702 methods. 5,184 methods were replaced by the same stub, 1,861 had RVA 0, 1,657 other RVAs; 941 type names were unreadable. A `<Module>::.cctor` with `VirtualProtect`/`VirtualAlloc` calls indicated a commercial protection/virtualizer. The constants, method signatures, P/Invokes, strings, and some simple translators nevertheless remained evaluable.
- `Win32/SystrayComponent.exe`: managed tray helper that subscribed to MQTT topics such as `Fan/Control`, `EC/Control`, and `RGBKeyboard_Control`.
- `Win32/M2Mqtt.Net.dll`: Paho MQTT client library.
- `Win32/PowerToys.KeyboardManagerEngine.exe`: unmodified Microsoft PowerToys 0.43.0.0 component for key mapping, not a hardware control path.

From the readable parts, central building blocks already emerged:

- `Define.ECSpec` with 257 constants, including `ADDR_BATTERY_CHARGE_LIMIT_UP = 0x07B9` and `ADDR_BATTERY_CHARGE_LIMIT_DOWN = 0x07D0`.
- `BatteryProtection2` with methods for upper/lower charge limits, health modes, and a command enum `GET`, `CHARGING_UP_LIMIT`, `CHARGING_DOWN_LIMIT`, `RECOVERY`.
- `FanBoost_Mode = 0x40` on `0x0751`, `FanBoost_Trigger = 0x04` on `0x0767`, status `0x04` on `0x0768`.
- ITE light constants and readable translators for brightness, speed, and direction, for example brightness levels `{0, 8, 22, 36, 50}` and speed codes `{10, 7, 5, 3, 1}`.
- P/Invokes on `ACPIDriverDll.dll`, `hid.dll`, `setupapi.dll`, `GPUInfoDLL.dll`, `UEFI_Firmware.dll`, and `powrprof.dll`.

Method obfuscation meant a hard limit for static analysis: The names and constants revealed the skeleton of the protocol, but the exact order, error handling, and state logic of many hardware actions could not be read from the IL. That is precisely why the path via dynamic observation of the unchanged original program was chosen later.

### 3.3 The Native Driver Chain

`ACPIDriverDll.dll` (Delphi/VCL, 19 exports) is a thin wrapper around the device `\\.\ACPIDriver`. It exports among others `ReadEC`, `WriteEC`, `ReadCMOS`, `WriteCMOS`, `ReadMEMB`, `WriteMEMB`, `ReadPCI`, `WritePCI`, `ReadIO`, `WriteIO`, `ReadIndexIO`, `WriteIndexIO`, `SMAPCTable`, and `TempRead1..3`/`TempWrite1..3`. It copies arguments into a global 4 MiB buffer and calls `DeviceIoControl`. For `ReadEC` the IOCTL is `0x9c40a488`, for `WriteEC` `0x9c40a48c`. There is no EC address check in the DLL.

The actual driver `UWACPIDriver.sys` (46,352 bytes, KMDF 1.15) is bound to `ACPI\INOU0000`. The INF file binds `ACPI\INOU0000`, the device name is `\DosDevices\ACPIDriver`. The driver builds an ACPI evaluation buffer with the signature `AeiC` from the method name and arguments, expects a response with `AeoB` signature, and uses the WMI path for this. The 23 IOCTLs cover, besides `ECRR`/`ECRW`, also memory, PCI, IO, CMOS, and vendor methods.

The method names are stored as a 4-byte table in the driver – apparently as `SMCR`, `SMCW`, `BRMM`, `DRCP`, and so on. When disassembling the helper function, however, it turned out that the bytes are packed big-endian into a DWORD; in the memory of the running AML, the method is therefore called `MMRB`, `PCRD`, or `T1RD`. This apparent triviality was decisive: Without it, one would have searched the ACPI namespace for methods that do not exist.

### 3.4 Why the Upstream Linux Driver Did Not Simply Help

The first comparison with the Linux driver `uniwill_laptop` and the TUXEDO sources was sobering but instructive:

- The DMI entry for `GM5IXxA` requires `DMI_SYS_VENDOR="TUXEDO"`. Our device reports `SchenkerTechnologiesGmbH`; a normal bind fails.
- The GM5IXxA descriptor sets `BATTERY_CHARGE_MODES` to `0x07A6` bits 5:4 – **not** `BATTERY_CHARGE_LIMIT` on `0x07B9`.
- The module parameter `force=1` enables many features but explicitly removes `BATTERY_CHARGE_LIMIT`. Forcing would therefore not only be risky but ineffective for the desired function.
- The upstream driver writes `100` initially during probe if `0x07B9` is read as 0 or >100. On our device, however, the observed baseline value is `0x00`; such a probe write would have been an unrequested firmware mutation.
- TUXEDO drivers additionally write fan, manual mode, and other registers during probe. Such side effects were incompatible with a fail-closed approach.

It was therefore clear: The public drivers could be used as a **reference for register meanings and behavioral ideas**, but not as a ready-made solution. A detailed comparative analysis follows in Chapter 9.

---

## 4. BIOS, Firmware, and ACPI Research

### 4.1 The Firmware Package: An Instructive Failure

The BIOS update contained the approximately 9.9 MB file `GMxIX7xN107A08_CAP.efi`. Contrary to the original assumption, this was not a conventional UEFI capsule but an AMI AFU flasher in version 5.15.03. Analysis of the file structure found an `@UAF` container at offset `0x97980` with the three substructures `@UII`, `@CMD0`, and `@ROM`.

The `@ROM` block comprised approximately 9.25 MB. The entropy in 1 MiB windows was about 8.00 bits/byte – a strong indication of compression, encryption, or both. Neither the first 0x300 bytes nor common LZMA/zlib assumptions led to a decodable stream. `UEFIExtract` found no firmware volumes in normal mode; in brute-force mode, only the flasher itself appeared as a PE32 image. The only `_FVH` hit was in a string area of the flasher, not in a real firmware volume.

Consequences:

- **Nothing was flashed and no firmware image was extracted.**
- The BIOS/EC payload was initially inaccessible via this path.
- The decisive progress came another way: I created a dump of the **running** ACPI tables of the device.

The investigation thus shifted from the update package to the already running firmware.

### 4.2 Live ACPI and the Custom AML Parser

The capture of the ACPI tables comprised a total of 32 files: an approximately 588 KB DSDT, 15 SSDTs, and standard tables such as APIC, FACP, DMAR, HPET, MCFG, and WSMT. The integrity of the captured files was verified using their checksums.

For the targeted examination of the vendor-specific AML methods, a custom AML namespace scanner and a partial disassembler in Python were created. The results were additionally verified against the raw data and hexdumps.

Central findings on `INOU0000`:

- `_HID = "INOU0000"`, `_UID = 0`, `_STA = 0x0B`.
- `_CRS` declares a `Memory32Fixed` region at `0xFE410000`, length `0x1000` (4 KiB).
- There is a mutex `UWOL`.
- `MMRW(addr, op, width, value)` dynamically creates a SystemMemory operation region at the passed address and reads/writes byte, word, or DWORD.
- `ECRR(addr)` calls `MMRW(0xFE410000 + addr, 0, 0, 0)` and returns the byte.
- `ECRW(addr, value)` calls `MMRW(0xFE410000 + addr, 1, 0, value)` and returns **nothing**.
- `MMRW` returns the sentinel `0xFFFFFFFE` for invalid operation/width.
- **Neither `ECRR` nor `ECRW` checks the address against the 4 KiB `_CRS` region.** `ECRW` also contains no `Delay`/`Sleep`. The 6 ms pause common in Linux drivers is a caller convention, not a firmware property.

The EC region itself is mapped via the device `EC0`: `ECMG` is a `SystemMemory` region at `0xFE410000` with 64 KiB length; `ECXP` is at `0xFE410400` and covers the battery/extended data. In the AML, many fields are named, including `CGLM` at `0x07B9` (7 bits), `BTP0` at `0x0704` (16 bits), `CYCN` at `0x04A6` (16 bits), `CPTM`/`XHPP` at `0x043E`, `PL1L`/`PL2L` at `0x046A`/`0x046B`, `FPMS` at `0x07CF`, and `GFID` at `0x07D2`.

### 4.3 Corrections to the Picture of the Windows Driver

The live AML comparison cleared up several assumptions:

- The methods `SMCR`/`SMCW` do not exist in the AML. Instead, there are `RCMS`/`WCMS` for CMOS accesses.
- `T1RD` returns a constant `0x77881122`, `T2RD` and `T3RD` are empty. These are not general EC or temperature reader routines.
- `T1WR` is an extensive vendor dispatch for power/GPU paths: PL1/PL2/PL4 via `EC0.APL1/APL2/APL4`, GPU power budget buffer in the `NPCF` object, `PWUP`/`PWBT`, notify paths. These areas were classified as high-risk and not implemented.
- `SMRW` is an in-AML buffer protocol: It copies 12 bytes into named AML buffers (depending on `GFID`) or reads a DWORD from them. It does not access the EC and is not an EC register path.
- `ABBC0F6F` is not a generic "GetSetULong" in the WMI mapping but points to the AML method `WMBC`; the WMI device `AMW0` is part of the OSD/event chain.
- `0x046B` is clearly `PL2L` in the live AML, not the second byte of a second fan RPM value. The Windows comment "second fan" was wrong for this firmware.
- `0x07D0` has **no named AML field**. It remains a gap between `FPMS 0x07CF` and `GFID 0x07D2`. The Windows name `ADDR_BATTERY_CHARGE_LIMIT_DOWN` is therefore only a static hint, not a confirmed EC function.

### 4.4 Verified EC Register Base

The following table summarizes the registers relevant for later control. It distinguishes between roles confirmed live/on the device, plausible candidates, and deliberately blocked areas.

| Address | Observed Role | Evidence / Status |
|---|---|---|
| `0x043E` | EC temperature (°C), corresponds to `CPTM`/`XHPP` | AML, T3, thermal benchmark; strongly supported for fan control |
| `0x044F` | Candidate for GPU-adjacent temperature value (`VGAT`) | read-only; high correlation with NVIDIA temperature, unit/sensor not proven |
| `0x0464/0x0465` | Main fan RPM, big-endian | T3/F1/F2; 2579 RPM at idle |
| `0x046A/0x046B` | `PL1L`/`PL2L`, mode-dependent (`0x8C`, `0x4B`, `0x2D`) | live AML + F2; no fan data |
| `0x046C/0x046D` | Second fan RPM, big-endian | F2 resolved; `0x046B` hypothesis discarded |
| `0x04A2` | Battery temperature candidate, raw values observed | semantics/unit unknown; never used as °C or threshold |
| `0x04A6/0x04A7` | Charge cycles (16 bits) | T3: 43; later 0 with new battery |
| `0x04AB` | RSOC, coarse capacity in % | T3/F2; matches sysfs |
| `0x0704/0x0705` | `BTP0`, ACPI battery trip point | AML; separate from charge limit; invariant 0 |
| `0x0740` | Project ID | T2: `0x19` (25); not in the static enum |
| `0x0741` | Ownership/fan mode; bit 0 = manual/ownership, bit 2 firmware-controlled, bit 3 unexplained | P2a/P2b/Windows trace; accepts inactive `0x00`/`0x04`, active `0x01`/`0x05` |
| `0x0751` | Fan control; bit 6 = fan boost | FB1/FB2a; baseline `0x10`, boost `0x50` |
| `0x0765/0x0766` | Support bytes, incl. fan boost support | FB1: `0xA1`/`0x84` |
| `0x0767` | Trigger byte, bit 2 = fan boost trigger | checked via read accesses; never written; FB2a showed it is not needed |
| `0x0768` | Status byte, bit 2 = fan boost status | read-only; reflects `0x0751` bit 6 |
| `0x078E` | Feature/support byte | observed `0xEC`; in TUXEDO sources interpreted among others as charging profile support bit |
| `0x07A6` | Bits 5:4 = native charging profile (`00`/`01`/`10`); other bits preserved | P1/P2b/Phase 40; baseline `0x01`, Eco `0x21`, Balanced `0x11` |
| `0x07B9` | `CGLM`, bits 6:0 = percentage charge limit, bit 7 = status | AML + Windows + upstream; physically tested but no hard stop observed; blocked |
| `0x07C5` | Split tables/mode; bit 7 = split, bit 3 = foreign bit observed after resume (`0x20`/`0x28`) | Windows trace, P2c/P2d, Phase 39F; bit 3 preserved, not interpreted |
| `0x07C6` | Bit 2 = custom fan table active | Windows trace, P2c/P2d; enable last |
| `0x07D0` | No AML field; static Windows name "charge limit down" | always observed `0x00`; **never write** |
| `0x0F00–0x0F5F` | 96-byte fan table: 6 blocks of 16 bytes (CPU/GPU end, start, duty values) | Windows trace + P2c/P2d; physically initial `00×96` |

This basis also gave rise to local hardware/firmware fingerprinting: DMI fields, BIOS version, EC version, and optionally ACPI table hashes are stored. If the fingerprint changes, previously qualified capabilities are no longer automatically considered valid.

---

## 5. BIOS and Firmware Emulation: What Was Actually Emulated – and What Was Not

The emulation was limited to selected hardware interfaces. A complete XMG BIOS was not emulated. The test environment consisted of four levels:

| Level | Actual Implementation | What It Provides – and What It Does Not |
|---|---|---|
| **BIOS/Firmware Image** | Analysis of the AMI AFU update package; `@UAF`/`@ROM` identified but not decoded | No emulation of the XMG BIOS or EC firmware; no flashing |
| **Live ACPI/AML** | Read-only capture of the real DSDT/SSDTs from the device; custom AML parser | Analysis of the real firmware interfaces; no execution in the emulator |
| **Modified ACPI Tables in the VM** | QEMU/OVMF firmware remained; an **additional synthetic SSDT** was loaded via `-acpitable` | Emulation of the `INOU0000` hardware interface, not of the rest of the BIOS |
| **Simulated EC Behavior** | AML methods `ECRR`/`ECRW` implemented in the synthetic SSDT on a 4 KiB buffer, with logging | Pure passive register model; no firmware policy, no real EC hardware, no SMM |

### 5.1 No Complete BIOS Emulation

The attempt to statically disassemble the BIOS/EC update package was a documented failure: The flasher contained a high-entropy `@ROM` block for which neither standard LZMA/zlib nor `UEFIExtract` could extract a firmware volume. There was therefore no XMG BIOS image that could have been loaded or analyzed in QEMU.

The VM continued to run on the normal QEMU/OVMF firmware. Its ACPI DSDT was not the XMG DSDT. Nor was a complete DSDT replacement installed; only a small SSDT was added. The real XMG ACPI tables served as **specification and reference**, not as the object of emulation.

### 5.2 The Synthetic `INOU0000` SSDT

The SSDT was compiled with `iasl` from a small ASL source and added to the VM via the QEMU option `-acpitable`. It essentially defined:

```asl
// Strongly simplified representation of the principle, not the complete AML code
Scope (\_SB) {
    Device (INOU) {
        Name (_HID, "INOU0000")
        Name (_UID, 0)
        Name (_STA, 0x0F)
        Name (_CRS, ResourceTemplate () { })   // empty due to PnP conflict in QEMU
        Name (ECB, Buffer(0x1000) { ... })      // 4096 byte virtual EC RAM
        Method (ECRR, 1) { ... }                // bounds check, logging, return ECB[Arg0]
        Method (ECRW, 2) { ... }                // bounds check, logging, write to ECB[Arg0]
        Method (SMRW, 1) { Return (0) }         // stub for the SMAPCTable path
    }
}
```

Technical details:

- **`_HID = "INOU0000"`, `_UID = 0`**: Exactly this ACPI ID was expected by the original `UWACPIDriver` and also by the Linux driver.
- **Empty `_CRS`**: The first attempt with the real `Memory32Fixed(0xFE410000, 0x1000)` led to a Windows PnP resource conflict in the QEMU/OVMF VM (`CM_PROB_NORMAL_CONFLICT`, code 12). With an empty ResourceTemplate, the driver bound cleanly and continued to use the ACPI method path. The missing memory resource was irrelevant for pure method emulation.
- **`ECB` as `Buffer(0x1000)`**: The virtual EC RAM was a named AML buffer, not a QEMU device model and not SMM memory. The lower `0x000–0x7FF` were initialized with observed physical baseline values; `0x800–0xFFF` contained `0xFF`.
- **`ECRR`/`ECRW`**: The methods checked `Arg0 < 0x1000`, read or wrote `ECB[Arg0]`, and logged every call via the QEMU `isa-debugcon` port `0xE9` to a host file.
- **`SMRW`**: The SMAPCTable calls of the service landed in a stub that returned zero. This led to expected null values in the service log, not to a real Smart APC table.
- **No firmware policy**: The virtual EC accepted every write access and retained it. It knew neither ownership gating nor charging algorithm nor temperature regulation nor hysteresis.

### 5.3 Adapted SMBIOS/DMI Data

Another necessary part of hardware emulation was the device identity. Initially, a libvirt `<sysinfo type='smbios'>` block did not change the values seen by Windows as desired. Only direct QEMU arguments in `<qemu:commandline>` (`-smbios type=0/1/2/3,...`) caused Windows to report:

- Manufacturer `SchenkerTechnologiesGmbH`, model `XMG FUSION (E24)`,
- SKU `XFU15E24`,
- Board `NB02` / `GM5IXxA`,
- BIOS manufacturer `American Megatrends International LLC`, version `N.1.07A08`, date `06.11.2024`.

The embedded controller version continued to be reported by QEMU/OVMF as `255/255`; it was not part of the SMBIOS emulation. Project ID (`0x0740=0x19`) and feature probe (`0x078E=0xEC`) instead came from the virtual EC register memory. The battery serial number in the later static ACPI battery was a fictitious VM identifier (`XMG-E24-VM-0001`), not a hardware identifier of the device.

### 5.4 QEMU/KVM, Windows, ACPI, and Virtual EC in Interaction

The actual chain in the test environment looked like this:

```mermaid
flowchart TD
    HOST["Linux Host<br/>libvirt/QEMU 10.2/KVM"] -->|"-smbios"| OVMF["OVMF/QEMU Firmware<br/>(not XMG BIOS)"]
    OVMF -->|"ACPI Tables"| WIN["Windows 11 Pro in Guest"]
    HOST -->|"-acpitable xmg_ec_ssdt.aml"| ACPI["synthetic SSDT<br/>INOU0000 + ECRR/ECRW/SMRW<br/>+ static BAT0/AC"]
    ACPI --> WIN
    WIN -->|"original UWACPIDriver.sys<br/>+ GCUService.exe"| INOU["INOU0000 Methods"]
    INOU -->|"ECB[0x000..0xFFF]"| VEC["virtual EC RAM<br/>(AML Buffer)"]
    INOU -->|"debugcon 0xE9"| TRACE["Host Trace File<br/>+ JSONL Collector"]
    WIN -->|"MQTT 127.0.0.1:13688"| TOOL["sanitized MQTT Client<br/>+ UI Actions"]
```

Important:

- The original binaries `GCUService.exe` and `UWACPIDriver.sys` were **not patched**; their hashes matched the originals extracted from the installer.
- The virtual EC was not provided via QEMU USB, SMBus, SMM, or a custom device model but was fully simulated in AML methods within the guest.
- The host trace path was purely read-only for analysis; there was no forwarding of virtual EC accesses to the physical EC of the notebook.
- The guest VM was an existing Windows 11 installation specifically used for this analysis (Build 26200, German interface). The Control Center version installed in it was 5.9.50.35 with `GCUService.exe` 1.0.2.70 and `UWACPIDriver` 10.48.11.331.
- For recording, a local QEMU debugcon channel, a temporary host HTTP job channel in the libvirt network, and a SYSTEM scheduled task agent in the guest were additionally used. These host changes were narrowly scoped and documented; QEMU required local AppArmor permissions for the SSDT and trace file.

### 5.5 What Insights the Controlled Environment Provided

The emulated firmware interface was not an end in itself; it first enabled the deep examination of the unchanged original program:

- The original service bound `ACPI\INOU0000\0` as `ACPIDriver` with status OK and reported **`ACPIDriver Init Ready !`** instead of `ACPIDriver Init Fail !`.
- All EC accesses of the service appeared as `ECRR`/`ECRW` calls with exact address, order, and value in the trace – without decompiling the protected .NET methods.
- The startup order became visible: first `0x0709`/`0x0708`, then `0x0741` via `current | 0x01` (ownership), then profile `0x07A6`, then RGB/fan initialization, finally table writes and `0x07C6=0x04`.
- The complete ordered shutdown path of the service became visible: `0x07C6` off, profile bits back, fan/performance registers, and **last** clearing `0x0741` bit 0.
- The MQTT action paths for battery profile and fan boost became reproducible: An injected `HEALTHYMODE` message triggered exactly the same `0x07A6` write as a UI click.
- The fan table init, the MQTT curve SET with 47-byte block, and the performance profile switches became observable as complete register sequences for the first time.
- The absence of `0x07B9`/`0x07D0` accesses over the entire trace duration was itself a strong result: The original program did not use the percentage charge limit path in this E24 instance.

### 5.6 Limits of Emulation and Transfer to Physical Hardware

The emulation had clear and documented limits:

1. **No real EC firmware**: The model implemented no ownership check, no charging curve, no temperature regulation, and no hysteresis. A write to `0x07A6` always "stuck" in the VM. This gap became visible during the first physical P1 attempt: On the real E24, the profile was reverted within fractions of a second without ownership.
2. **No real ACPI-WMI environment**: The synthetic SSDT emulated `INOU0000` and the EC methods but not the complete WMI/OSD ecosystem of the real BIOS (AMW0, events, `_Q53`, etc.). The physical fan boost button and its WMI notification `0xD2` were observed separately on real hardware.
3. **Mock values are not firmware defaults**: The fan table area was initialized with `0xFF` in the virtual EC. The table bytes `0xFF`/`0xFE`/`0x00` visible in the trace were software writes on a mock, not valid E24 curves. Physical capture without write access later yielded `00×96`.
4. **No GPU/hardware policy**: The VM had no discrete NVIDIA GPU and no real sensors; GPU curves, hysteresis, and real fan response could not be represented.
5. **No suspend/resume**: QEMU/OVMF reported S3/S4 as unsupported; a host pause/resume was not an ACPI S3. Real suspend/hibernate paths had to be examined physically.
6. **No dynamic battery hotplug**: A dynamic battery ACPI variant reading from the `ECB` buffer proved unstable in Windows (hanging battery query, repeated service initialization) and was discarded after the failed attempt. Static AC-online/AC-offline variants were used instead.

Consequence: The VM provided **software behavior on mock hardware**, not **firmware behavior on real hardware**. Every hypothesis from the VM had to be confirmed, qualified, or rejected through physical observation. The later validation chain in Chapter 10 makes this distinction explicit.

---

## 6. Instrumentation of the Windows Test Environment and Dynamic Traces

### 6.1 The Test Environment

The test environment was a Windows 11 Pro VM (Build 26200) under QEMU 10.2.1 and libvirt 12.0.0. The virtual machine was based on the Q35 machine type (`pc-q35-10.2`) and had 12 vCPUs, 18 GiB RAM, and an isolated network connection.

To systematically examine the behavior of the Windows Control Center and to be able to reproduce individual attempts, the virtual machine was extended with several interfaces for control and data acquisition:

- **Communication between host and guest:** A dedicated HTTP-based communication channel enabled the transfer of PowerShell scripts and the return of investigation results. Network access was restricted to the virtual subnet and the required port.
- **Automation within the VM:** A PowerShell service running as SYSTEM based on a scheduled Windows task enabled repeatable investigations with administrative rights, including across guest reboots.
- **Data acquisition:** The investigation combined EC traces via QEMU debugcon, a custom MQTT client, registry and event logs, and PnP and DMI queries. USB captures were added later for the examination of keyboard lighting.
- **Extension of virtual hardware:** The synthetic SSDT was included via `-acpitable`. Trace output was done via `-chardev file` and `-device isa-debugcon`. Additionally, the SMBIOS data was adapted and the AppArmor configuration extended for access to the required files.

During the examination of ACPI and EC communication, there was no direct connection to the corresponding physical hardware of the notebook. Only for the later analysis of the RGB protocol was USB passthrough used specifically.

The virtual machine thus served not merely as an execution environment for the Windows Control Center but as an instrumented test bench. Through the emulated ACPI interfaces and the virtual EC, hardware accesses could be observed, logged, and repeated under controlled conditions.

### 6.2 Trace Channels and Limits of Observability

Dynamic analysis combined several observation levels to trace the communication between user interface, Windows service, kernel driver, and virtual hardware.

| Channel | Observed Information | Limits of the Investigation |
|---|---|---|
| ACPI method boundary (`INOU.ECRR`/`ECRW`) | Exact register address, old and new value, order, sequence number, and temporal assignment via the host collector | No assignment to individual threads or processes, no raw IOCTL buffers |
| MQTT on `127.0.0.1:13688` | Topics and payloads of communication between user interface and service as well as specifically sent MQTT messages | No immediate insight into the internal processing of the messages |
| Registry and event logs | `HealthProtectionStatus`, `BIOS_PROJECT_ID`, `TypeCSupport`, service initialization, `ACPIDriver Init Ready/Fail`, and error events | No NVRAM contents |
| User interface documentation | Screenshots of profile selection, dialogs, battery states, and visible functional states | No statement about internal hardware communication without comparison with the recorded traces |
| UEFI variables | Examination of possible read access | No complete evaluation of variable contents, no write accesses or NVRAM changes |
| Static binary analysis | PDB symbols, metadata, constants, MQTT templates, and P/Invokes | No runtime decryption of the protected IL methods |

The ACPI method boundary proved to be the most important observation level for reconstructing EC communication. It made visible which EC addresses the original `GCUService` actually accessed via the original `UWACPIDriver`, regardless of whether the associated program logic was statically analyzable or protected by obfuscation.

The internal IOCTL mapping was additionally reconstructed from static driver analysis and compared with the recorded ACPI method calls.

Another central observation level was MQTT communication. Since `GCUBridge` operated a local broker on `127.0.0.1:13688`, the message exchange between user interface and service could be examined with a custom MQTT client. The credentials required for this were used exclusively at runtime and were not stored in scripts, logs, or documentation.

By specifically sending individual MQTT messages, it was then possible to check which hardware accesses they triggered. For example, a `HEALTHYMODE` message led to the same write access to EC register `0x07A6` as the corresponding profile selection in the user interface.

This made it possible to experimentally understand the relationship between user action, MQTT message, and EC register access.

### 6.3 Observed Lifecycles and Command Sequences

The trace data showed a consistent pattern across multiple start and test phases:

- **Start:** First `0x0709` and `0x0708` were set, then the ownership RMW on `0x0741` (`current | 0x01`), then profile application via `0x07A6`, then RGB/fan initialization, table writes, and `0x07C6=0x04`. The exact order and timing were documented in a clean startup sequence.
- **Profile switch:** A UI click or MQTT command led to an RMW on `0x07A6` (`(old & ~0x30) | profile bits`). The registry was updated accordingly; `0x0741` was not written again.
- **Performance modes and fan:**

  - Enthusiast/Performance: `0x0743=0x04`, `0x0744=0x5F`, `0x0751` from `0xA0` to `0x00`; tables rewritten; `0x07C6=0x04`.
  - Balanced: `0x0743=0x04`, `0x0744=0x5F`, `0x0751` to `0xA0`; tables rewritten; `0x07C6=0x04`.
  - Manual profile: `0x0727=0x40`, `0x0751=0x00`, `0x0726=0x80`, tables; `0x07C6` toggled.
  - Fan boost: `0x0751` bit 6 (`0xA0→0xE0` in the mock), `0x0727`/`0x0726` unchanged; **no** `0x0767` trigger write in the UI toggles.
  - Manual fan control: `0x07C5` bit 7 (`0x20↔0xA0`); fan dynamics via `0x0787` (`0x00→0x83`, slider `0xE4`, off `0x00`).
- **MQTT curve SET:** The UI metadata template and a verified MQTT roundtrip showed that `SET_FAN_SPEED_CURVE_SETTING` with `Type:"CPU"` or `"GPU"` and `T0..T15` writes exactly the duty bytes of the selected 47-byte block with `2 × percent`; the temperature bytes are written unchanged. The custom mode remains active.
- **Orderly service stop:** `0x07C6 0x04→0x00`, `0x07A6` profile bits back, `0x0751`, `0x0727`, `0x0726`, `0x0786/0x0787`, then `0x0741 0x01→0x00` **as the last write**.
- **Hard process kill:** No cleanup; on service restart, `0x0741=0x01` was found and confirmed with `0x01→0x01`. A kill of `GCUBridge`, however, led to the cleanup sequence of the child process.
- **UI close:** No EC accesses; broker and service continued running.
- **Windows shutdown/reboot:** The service crashed with an unhandled .NET exception; there was no orderly `0x0741` release. On the next boot, the virtual EC initialized `0x0741=0x00`, and the service then set it back to `0x01`. Whether real hardware retains the owner state across an OS shutdown thus remained an open physical question.
- **Suspend/Resume:** Was not available in the guest (firmware reported S3/S4 as unsupported); QEMU pause was not an ACPI S3 and generated no guest EC activity.

### 6.4 Synthetic Battery and Power Supply Simulation

To observe battery-dependent UI paths, the SSDT was extended with `AC` (`ACPI0003`) and `BAT0` (`PNP0C0A`):

- **Static AC-online/charging variant:** `_PSR=1`, `_BST={state=2, rate=2074 mA, remaining=4800 mAh, voltage=16114 mV}`, `_BIF` with 6400 mAh design/last full capacity, 15480 mV design voltage, Li-Ion. Windows reported 75% and "Charging".
- **Static AC-offline/discharging variant:** `_PSR=0`, `_BST={1, 850 mA, 4800 mAh, 16114 mV}`; Windows reported 75%, "Discharging", and approximately 5 h 38 min remaining.
- The values were based on previously measured E24 quantities (6.4 Ah design, 4.8 Ah at 75%, ~16.1 V, 2.074 A charging) but were static test data, not real battery measurements.
- With the battery visible, the "Battery Status" page with capacity and remaining time also appeared; the "Charging Profile" page remained the only charging-profile-related control. **No** percentage slider appeared, and `0x07B9`/`0x07D0` remained untouched in all valid runs (0 of 29,972 EC accesses).
- The first dynamic variant, in which `_BST`/`_PSR` read bytes from `\_SB.INOU.ECB`, led to an unreliable battery display, a hanging WMI query, and a repeated service/table initialization loop. This run was archived as a failed attempt and not used for behavioral derivation.

### 6.5 The Mock Limit as Methodological Discipline

The trace documents consistently mark which statement was directly observed on the original program (e.g., `[O]`), which comes from the mock environment (`[M]`), which is only an inference (`[I]`), and which was physically verified (`[P]`).

This was not pedantry but necessary epistemology: The virtual EC could show that `GCUService` writes `0x0741 |= 0x01` at startup and then changes `0x07A6`. But it could not show whether the real E24 firmware requires this order, discards the profile value without ownership, what influence the fan table has on real fans, or whether `0x07B9` actually causes a charge stop. These questions were answered only by the later physical experiments.

---

## 7. Reconstruction of Hardware Communication

### 7.1 Two Separate Transport Paths

Hardware communication on the E24 runs over two completely different transports:

1. **EC registers via ACPI:** `ECRR(addr)`/`ECRW(addr, value)` as byte transactions via `INOU0000` and the 64 KiB EC window at `0xFE410000`. This path is used for fans, ownership, battery profile, charge limit, power limits, and telemetry.
2. **ITE HID for keyboard RGB:** The controller `048d:600b` runs via 8-byte feature reports and 64-byte interrupt OUT packets. It has nothing to do with the EC register space; the EC RGB addresses `0x0769`–`0x076B` from older Uniwill boards are not the active path here.

Additionally, there is a thin WMI/OSD layer: The physical fan boost button triggered a WMI ACPI event of type `0xD2`; the actual state change, however, took place in the EC (`0x0768` bit 2, `0x0751` bit 6). The WMI event was the notification to the OS, not the command itself.

### 7.2 The ECRR/ECRW Rules

From AML, Windows driver, and upstream sources, a precise picture emerges:

- `ECRR` reads exactly one byte at `0xFE410000 + addr`; `ECRW` writes exactly one byte and returns no result.
- The AML accesses a dynamic `SystemMemory` region and protects itself only with the mutex `UWOL`.
- There is **no** check in the AML whether `addr` is within the declared 4 KiB region or even within the EC window.
- The 6 ms wait between accesses is a caller convention. It is important because the EC is read sequentially and non-atomic snapshot reads could otherwise be inconsistent.

This is precisely why all production accesses were moved into kernel modules: The modules know only fixed, explicitly permitted addresses and values, check DMI/BIOS/EC fingerprint and `INOU0000`, serialize access, and do not execute arbitrary user input.

### 7.3 Ownership as a State Machine

`0x0741` is not a simple "on/off" bit but a state field with firmware-controlled components:

| State | Observed Values | Meaning |
|---|---|---|
| Inactive | `0x00`, `0x04` | Bit 0 = 0; bit 2 can be 0 or 1 |
| Active | `0x01`, `0x05` | Bit 0 = 1; bit 2 can be 0 or 1 |
| Unexpected | all other 252 values | fail-closed, no blind recovery |

The firmware can change bit 2 itself during an active session (`0x05 → 0x01`). It is therefore wrong to try to enforce a historical byte value `0x04`. The safe rule is:

- Only set/clear bit 0, take over the remaining bits from a fresh read.
- Check accepted states instead of exact historical values.
- Log changes of bit 2 but do not "correct them back".
- For an unexpected value, **do not** write but enter an explicit review/fault state.

Since read-modify-write at the EC level is not atomic, there is a theoretical race with the firmware between `ECRR` and `ECRW`. The implementation reduces the risk through fresh reads, exactly one write per transition, acceptance classes, and an independent watchdog.

This insight fundamentally changed the further design of hardware control. Instead of restoring previously read register values unchanged, the implementation had to distinguish between self-controlled bits and firmware-controlled states.

The goal was no longer restoration of a historical register image but return to a valid operating state taking into account firmware changes in the meantime.

This principle became a central component of the later kernel modules and their recovery logic.



### 7.4 Fan Table and Native Temperature Regulation

The physical fan table occupies `0x0F00–0x0F5F` as 96 bytes in six 16-byte blocks:

| Block | Address | Role |
|---|---|---|
| CPU `UpT` | `0x0F00–0x0F0F` | Temperature thresholds for upward transitions |
| CPU `DownT` | `0x0F10–0x0F1F` | Temperature thresholds for downward transitions |
| CPU `Duty` | `0x0F20–0x0F2F` | PWM raw values 0–200 = `2 × percent` |
| GPU `UpT` | `0x0F30–0x0F3F` | analog for the second channel |
| GPU `DownT` | `0x0F40–0x0F4F` | analog |
| GPU `Duty` | `0x0F50–0x0F5F` | analog |

Capture without write access on 19 December yielded: **all 96 bytes were `0x00`**, while automatic firmware cooling operated normally (`0x07C6 = 0x00`, `0x07C5 = 0x20`). The zero area is therefore not a valid active curve set but a disabled/empty custom area. Automatic firmware regulation uses different internal data or an invisible state.

The central finding about the XMG architecture came later: With a valid table, the host writes the configuration **once**, and the EC firmware then takes over temperature evaluation and PWM ramp autonomously. During observed autonomous temperature transitions, **zero host EC write accesses** occurred. This distinguishes XMG from a TUXEDO-like model in which a userspace service calculates and writes setpoints every second.

The exact table-to-EC mapping is not intuitive – it was only determined from Windows traces with different test values and later confirmed on the device:

- `EC UpT[0..14] = Vendor UpT[1..15]`, `EC UpT[15] = 255`
- `EC DownT[0] = 0`, `EC DownT[1..15] = Vendor DownT[0..14]`
- `EC Duty[k] = 2 × Vendor Duty[k]`

Anyone naively copying vendor rows 0..15 into the EC blocks shifts all temperature thresholds by one row. That was the cause of several initially incomprehensible observations.

### 7.5 Battery Profile and Charge Limit

The source situation for the battery was split from the beginning:

- **AML:** `CGLM` at `0x07B9` is a 7-bit field. `BAT0._BST` sets ACPI status bit 3 ("not charging") when `CGLM` is between 1 and 99. `0x07D0` has no AML field.
- **Windows:** `ADDR_BATTERY_CHARGE_LIMIT_UP = 0x07B9`, `ADDR_BATTERY_CHARGE_LIMIT_DOWN = 0x07D0`; `BatteryProtection2` methods and commands are present, but the method bodies are protected.
- **Upstream Linux:** `0x07B9` bits 6:0 as `charge_control_end_threshold`, bit 7 as volatile status `CHARGE_CTRL_REACHED`; write accesses never clear bit 7 but mask `0x7F`. However, the GM5IXxA entry uses `BATTERY_CHARGE_MODES` (`0x07A6[5:4]`) and no `0x07B9` limit.
- **Windows VM:** Not a single access to `0x07B9` or `0x07D0`; only `0x07A6` profile switches.

There were thus three competing hypotheses: a percentage limit via `0x07B9`, a second threshold via `0x07D0`, and native profiles via `0x07A6`. The truth had to be clarified physically – and the resolution turned out differently than hoped.

---

## 8. Reconstructed Command Chains: From Click to Hardware Operation

The following presents complete chains across all abstraction layers. Each chain distinguishes what was observed in the Windows mock, what is statically proven, and what was later confirmed on the device.

### 8.1 Battery Profile: UI Click to EC RMW

**Observed chain (Windows VM, original software unchanged):**

1. **UI:** The user selects one of the three options in the Control Center under "Battery → Charging Profile": Maximum Capacity (High), Balanced, or Eco/Stationary.
2. **MQTT:** The UI publishes a JSON action on `BatteryProtection/Control`:
   - `{"Action":"PERFORMANCEDMODE"}` for High,
   - `{"Action":"BALANCEDMODE"}` for Balanced,
   - `{"Action":"HEALTHYMODE"}` for Eco.
   A periodic status query uses `{"Report":"GET"}`; the service responds on `System/BatteryProtection` with status JSON.
3. **GCUService:** The service (which has already set `0x0741` bit 0 at startup) reads `0x07A6` via `ECRR` and then writes via `ECRW` `(old & ~0x30) | profile bits`:
   - High: `0x00` in bits 5:4,
   - Balanced: `0x10`,
   - Eco: `0x20`.
   Non-profile bits are preserved. In the trace, for example, `0x19→0x09` (High), `0x09→0x19` (Balanced), `0x19→0x29` (Eco) appeared; bit 3 (`0x08`) had been set earlier when a UI context was opened and was not changed by the profile switches.
4. **Registry:** In parallel, `HKLM\SOFTWARE\OEM\GamingCenter2\BatteryProtection2\HealthProtectionStatus` is set to `0`/`1`/`2`. On the next service start, this value is read and the profile is applied again.
5. **EC:** The virtual EC stores the value. On real hardware, the profile is maintained only under active ownership; without it, the EC reverts to High within about 2 s.

**Steps that did not occur:** No `0x07B9`, no `0x07D0`, no `0x0741` write during profile change, no immediate readback after `ECRW`. The six limited MQTT candidates for `CHARGING_UP_LIMIT` generated no EC access; the protected method bodies did not reveal the trigger.

**Physical supplement:** On the real E24, the chain from `0x0741` and `0x07A6` was reproduced in P2a/P2b/Phase 40. The profile remained stable under ownership, was reset after release, and showed no measurable capacity limit in the complete charging curves.

### 8.2 Startup, Ownership, and Orderly Service Stop

**Startup chain (mock observation, clean AC boot):**

1. Service initialization writes `0x0709=0x05`, `0x0708=0x01`.
2. `ECRR 0x0741` returns `0x00` or `0x04`; `ECRW 0x0741` writes `current | 0x01` (`0x04→0x05` or `0x00→0x01`).
3. Profile application via `0x07A6` (RMW bits 5:4).
4. RGB/trigger/fan configuration: among others `0x078C`, `0x0767`, `0x0751`, `0x0727`, `0x0726`.
5. Fan table initialization: `0x07C6 0x04→0x00`, 94 table writes, `0x07C6 0x00→0x04`.
6. Later periodic polls confirm `0x0741`/`0x07A6` unchanged.

**Stop chain (graceful service stop, 9 ECRW in this example):**

1. `0x07C6 0x04→0x00` (custom fan off)
2. `0x07A6` profile bits back to High (e.g., `0x29→0x09`), non-profile bits preserved
3. `0x0751` back to `0xA0`
4. `0x0727 0x40→0x00`, `0x0726 0x80→0x00`
5. `0x0786/0x0787→0x00`
6. `0x07A6` again (no-op)
7. **Last:** `ECRR 0x0741` → `ECRW 0x0741` `current & ~0x01` (`0x01→0x00`)

This order – first retracting dependent subsystems, releasing ownership last – became the model for the custom restore architecture.

### 8.3 Fan Boost: UI/MQTT to Hardware

**Windows VM (mock observation):**

1. UI sends `{"Action":"FAN_BOOST_ON"}` or `FAN_BOOST_OFF` on `Fan/Control`.
2. `GCUService` reads `0x0751`, writes the RMW result `0xA0→0xE0` (mock baseline) or `0xE0→0xA0`.
3. `0x0727`/`0x0726` are read and written back unchanged.
4. **No `0x0767` trigger write** was observed in these UI toggles; the service wrote directly to `0x0751` bit 6.
5. `0x0768` remained a status byte in the mock; on real hardware, the FB1 test confirmed that the firmware sets it to `0x04` as soon as boost is active.

**Physical chain:**

- Physical button: EC sets `0x0751` bit 6, `0x0768` bit 2; WMI event `0xD2` notifies the OS. No software trigger needed.
- Software FB2a: A single `ECRW(0x0751, 0x50)` (with baseline `0x10`) is sufficient; after about 200 ms status `0x04` appears; fan PWM rises to 200/200 and ~5,600 RPM. To end, an `ECRW(0x0751, 0x10)`.
- In the production native curve architecture, the table remains unchanged; boost is an overlay via `0x0751` bit 6 and costs exactly two writes per cycle.

### 8.4 Fan Curve: MQTT SET, Table Initialization, and Their Limits

**MQTT curve SET (mock + original service verified):**

1. UI metadata contains the template `{"Action":"SET_FAN_SPEED_CURVE_SETTING","Name":"M4T1","Type":"CPU"|"GPU","T0":...,"T15":...}` as well as `GET_FAN_SPEED_CURVE_SETTING` and `RESTORE_FAN_SPEED_CURVE_SETTING`.
2. The service accepts `Type` only as string `"CPU"` or `"GPU"`; numeric enum values did not work in the test.
3. It writes the selected 47-byte block:
   - 16 `UpT` bytes with old values,
   - 15 `DownT` bytes (rows 1–15) with old values,
   - 16 `Duty` bytes with `2 × T_i`.
   CPU affects `0x0F00+i`, `0x0F11+i`, `0x0F20+i`; GPU `0x0F30+i`, `0x0F41+i`, `0x0F50+i`. `0x0F10`/`0x0F40` are not written.
4. The custom mode remains active; there are no `0x07C5`/`0x07C6`/`0x0751` writes. A subsequent `GET` returns the updated duty values.

**Table init on profile switch/reset (mock):**

- CPU and GPU blocks are each written with 47 ECRW, 94 in total per complete pass; the order within a block is `UpT[i]`, `DownT[i+1]`, `Duty[i]` for `i=0..14`, then `UpT[15]`, `Duty[15]`.
- Beforehand `0x07C6` is deactivated, afterward set to `0x04`. A reset can generate 282 writes (each of the 94 addresses three times in nested passes).

**Important disclosure:** The wire format of the `SET` packet was reconstructed from the UI metadata and experimentally confirmed by specifically sent MQTT messages to the original Windows service. The actual meaning of the table values was then checked through read-only capture and controlled experiments on the physical device.

### 8.5 Performance Profile Switches and Fan Table Reinitialization

A switch of the firmware performance profile (Enthusiast/Balanced/Manual) is a complex, multi-stage chain:

1. UI sends a `Fan/Control` action such as `OPERATING_GAMING_MODE`, `OPERATING_OFFICE_MODE`, or `OPERATING_CUSTOM_MODE`.
2. The service writes the profile/performance registers (`0x0743`, `0x0744`, `0x0751`, `0x0727`, `0x0726`) and/or mode bits.
3. It deactivates `0x07C6`, writes the 16-point tables for CPU and GPU, sets `0x07C5` split if necessary, and activates `0x07C6` last.
4. The UI reads the new status via `Fan/Status` and displays the mode name.

The physical counterpart of these performance modes appeared in F2: A physical key press switched `0x0751` (`0x30→0x20→0xA0`) and `PL1L`/`PL2L` (`0x8C→0x4B→0x2D`) – without Linux seeing an event. The firmware modes are therefore internal to the EC and not coupled to the Linux `power-profiles-daemon`; this separation was an important finding for later product design.

### 8.6 TUXEDO Command Chains in Comparison

For the comparative examination, the public TUXEDO Control Center and driver sources (TCC v3.1.4, `tuxedo-drivers` v4.26.1, historical `tuxedo-keyboard` v3.2.14) and upstream Linux were read – without installation or execution.

**TUXEDO charging profile (click to EC):**

1. UI (Electron/Angular) calls D-Bus methods of the daemon `com.tuxedocomputers.tccd`.
2. `ChargingWorker` stores the selection **first** in `/etc/tcc/settings` and then, if necessary, writes the sysfs path `/sys/devices/platform/tuxedo_keyboard/charging_profile/charging_profile`.
3. The kernel driver (`uniwill_keyboard.h`) reads `0x07A6`, clears bits 5:4, writes the new profile number, and writes the full byte back via WMI or direct EC ports.
4. The driver performs no explicit readback in the setter; the GUI displays the stored value, not necessarily a fresh EC readback. The sysfs show path reads the EC.
5. On AC adapter change and after resume, the driver rewrites the last written shadow value; TCC is restarted after resume via `tccd-sleep.service` and applies the stored setting.

**TUXEDO percentage limit:**

1. TCC uses generic `power_supply` sysfs attributes (`charge_control_start_threshold`, `charge_control_end_threshold`, `charge_type`) of the first battery.
2. Manual save writes start then end threshold; presets write `charge_type` first, then end, then start threshold – each separate D-Bus/sysfs calls without transaction.
3. TCC does not store these thresholds in `/etc/tcc/settings` and does not reapply them after resume.
4. The actual `0x07B9` implementation comes from upstream `uniwill-acpi.c`: mask `0x7F`, bit 7 preserved, value 0 written as 1, read values 0/>100 reported as 100; probe writes `100` on invalid value; suspend saves the full byte, resume restores the lower 7 bits. On AC reconnect, `0x07B9` is **not** restored.
5. TUXEDO's own drivers contain no `0x07D0` implementation; `0x07D0` does not appear in any of the examined open-source repositories.

**TUXEDO fan control:**

1. TCC `FanControlWorker` runs with a 1000 ms timeout, reads temperature values, and calculates a setpoint from profile or custom curve (1 °C interpolation).
2. Depending on platform, it writes via `hwmon` PWM (`fanN_pwm`, `fanN_pwm_enable`) or via `tuxedo_io` IOCTLs (manual mode, fan speed, temperature).
3. The `tuxedo-drivers` path initializes the 96-byte table if needed (`uw_init_fan`, split bit, custom enable) and then writes only one duty byte per call (`0x0F20`/`0x0F50`) plus direct PWM values to `0x1804`/`0x1809` (`direct_fan_control`). The table is therefore **not** rewritten every second.
4. Upstream `uniwill-acpi.c` offers only read-only `hwmon` and no fan write path.

**TUXEDO keyboard lighting:**

- TCC `LightingListener` uses LED classes (`multi_intensity`, brightness via UPower or `brightness`) and additionally detects ITE HID and `tuxedo_nb04` paths.
- `tuxedo-drivers/uniwill_leds.h` uses EC registers for certain Uniwill devices: RGB `0x0769`–`0x076B` (scaled 0..50), trigger `0x0767` bit 5, brightness `0x078C`; for ITE 8291 keyboards, there is a separate `ite_8291.c` driver with SKU-specific color corrections ("reduce pink" branches).
- Upstream `uniwill-acpi.c` uses `0x0749`–`0x074B`/`0x07E3`–`0x07E5` for lightbar and `0x0769`–`0x076B`/`0x078C` for white/RGB keyboard.

**TUXEDO performance:**

- `ODMProfileWorker` prefers `platform_profile` (TUXEDO platform or ACPI), otherwise `tuxedo_io`; `ODMPowerLimitWorker` writes TDP values via `tuxedo_io`; `CpuWorker` sets governor/EPP in `/sys/devices/system/cpu`.

### 8.7 Comparison of Command Chains

| Function | XMG Windows Control Center | TUXEDO Control Center + Drivers | Our Linux Solution |
|---|---|---|---|
| UI/IPC | UWP ↔ MQTT 13688 ↔ `GCUBridge` ↔ `GCUService` | Electron ↔ D-Bus `tccd` ↔ Worker | Rust/GPUI ↔ strictly permitted helper ↔ Unix socket service |
| EC transport | `ACPIDriverDll`/`UWACPIDriver` → ACPI `ECRR`/`ECRW` | `tuxedo_keyboard`/`uniwill_wmi` → WMI or direct ports `0x8a..0x8e`; upstream: ACPI `ECRR`/`ECRW` + 6 ms | ACPI `ECRR`/`ECRW` in kernel module, 6 ms, allowlist |
| Ownership | `0x0741 \|= 0x01` at start; clear last on stop | Probe/resume sets `0x0741=0x01`; WMI driver holds it | Explicit lease, masked bit 0, state classes, kernel watchdog |
| Charging profile | `0x07A6` RMW bits 5:4; registry value at start | `0x07A6` RMW bits 5:4; `/etc/tcc/settings`; driver shadow | `0x07A6` RMW bits 5:4, bits 0/3 preserved, ownership hold |
| Percentage limit | Static metadata `0x07B9`/`0x07D0`; not used in UI/trace | Generic `power_supply` path; driver only upstream `0x07B9`; no `0x07D0` | `0x07B9` blocked, `0x07D0` forbidden; no percentage slider |
| Fan architecture | Writes complete table once; EC regulates autonomously | Userspace 1 s control loop + one-time table init + direct PWM writes | Native firmware curve: configuration once, then 0 periodic writes; kernel handles restore/watchdog |
| Keyboard RGB | ITE HID `048d:600b` (HID reports); EC RGB only as alternative model path metadata | LED class/UPower, EC RGB on Uniwill, separate ITE driver | Direct native ITE HID backend, no EC RGB, no NVRAM |

---

## 9. Comparative Analysis: XMG Windows, TUXEDO Linux, and Upstream Linux

### 9.1 TUXEDO Software Architecture

The TUXEDO Control Center is an Electron/D-Bus application with a system daemon `tccd` and several workers. Particularly relevant for hardware research were:

- **`ChargingWorker`** for charging profiles and generic `power_supply` thresholds,
- **`FanControlWorker`** for timed fan curves,
- **`LightingListener`** for LED class and TUXEDO-specific paths,
- **`ODMProfileWorker`/`ODMPowerLimitWorker`/`CpuWorker`** for performance profiles, TDP, and CPU governor,
- **`StateSwitcherWorker`** for AC/battery-dependent profile switching.

Configuration is in `/etc/tcc/settings`; the daemon stores profile and priority before writing. The hardware-near paths are in `tuxedo-drivers` (`uniwill_keyboard.h`, `uniwill_wmi.c`, `tuxedo_io.c`, `ite_8291.c`, etc.) and in the upstream kernel (`uniwill-acpi.c`).

### 9.2 Hardware Accesses in Comparison

| Aspect | XMG Windows | TUXEDO Linux | Upstream Linux |
|---|---|---|---|
| EC access | ACPI methods via `INOU0000`, driver with `AeiC` buffer | WMI/EC ports in `tuxedo_keyboard`/`uniwill_wmi`; `tuxedo_io` for native IOCTLs; upstream ACPI `ECRR`/`ECRW` | ACPI `ECRR`/`ECRW` via regmap, 6000 µs delay |
| Fan write | Own service writes tables/control registers | Userspace worker writes setpoints; driver writes table once + direct PWM writes | No write path, only read-only `hwmon` |
| Fan regulation | EC firmware evaluates table autonomously | Userspace control loop (approx. 1 s) | Telemetry only |
| Battery profile | `0x07A6[5:4]` via service | `0x07A6[5:4]` via `tuxedo_keyboard`, held by driver shadow | `charge_types` → `0x07A6[5:4]` (only with CHARGE_MODES) |
| Percentage limit | Metadata present but not used in UI/trace | Generic `power_supply` path | `0x07B9[6:0]` (only with CHARGE_LIMIT) |
| RGB | ITE HID or EC RGB depending on model | LED class/EC/ITE driver depending on model | Lightbar/keyboard EC registers |
| Performance | Vendor WMI/EC modes, no `platform_profile` | `platform_profile`/`tuxedo_io`, CPU governor | Only read-only hwmon, no `platform_profile` |
| Persistence | Registry + partly NVRAM fields (not used) | `/etc/tcc/settings`, driver shadow | Kernel cache, suspend snapshot |

### 9.3 Similarities

- **Uniwill register base:** Many registers match: `0x0741`, `0x07A6`, `0x07B9`, `0x078E`, `0x07C5`, `0x07C6`, `0x0751`, `0x0F00–0x0F5F`, `0x0464/0x0465`, `0x046C/0x046D`.
- **Operating concepts:** Three charging profiles (High/Balanced/Eco or High Capacity/LongLife/Trickle), split tables, custom fan table with enable bit, fan boost as bit 6 on `0x0751`.
- **Diagnostic traps:** Older `tuxedo-keyboard` versions had a `bool` bug when saving the profile (`0x20` collapsed to `1`), underscoring the importance of correct typing and readback. Upstream potentially writes `0x07B9=100` during probe; TUXEDO drivers write additional registers during probe. Both were a warning for our fail-closed design not to load these drivers blindly.
- **Feature detection:** Bit 3 in `0x078E` is read by TUXEDO/upstream as an indication of charging profile support; on our E24, `0x078E=0xEC`, so this bit is also set. That was a useful hint but not proof of a specific firmware policy.

### 9.4 Differences and Their Significance for the Custom Architecture

The decisive differences were not merely cosmetic:

1. **Firmware-managed vs. userspace-managed fan curve.** The XMG Windows trace showed that the 96-byte table is written once and the EC firmware takes over temperature evaluation and PWM ramp. TUXEDO uses a 1 s userspace control loop and direct PWM writes. The philosophical decision for the custom Linux implementation – **native XMG firmware curve as configuration, no permanent PWM control loop** – followed from the physical observations of the P2d series and the comparison with TUXEDO. Copying the TUXEDO model would have missed the XMG peculiarity.
2. **ITE HID vs. EC RGB.** TUXEDO drivers address EC registers `0x0769`–`0x076B` for many Uniwill models. On the E24, the active keyboard path was instead `048d:600b` with HID feature/interrupt reports. An EC-based RGB model would have had no effect on this device.
3. **MQTT vs. D-Bus/Sysfs.** XMG uses a local MQTT broker with JSON actions and a registry/UWP context; TUXEDO uses D-Bus with sysfs accesses. For protocol reconstruction, this meant: The MQTT level was directly observable on the original, while on TUXEDO the D-Bus/worker/sysfs chain was statically readable from the source code.
4. **Percentage limit path.** TUXEDO's own stack implements no percentage limit; its UI uses generic `power_supply` attributes that exist only if a driver provides them. Upstream `uniwill-laptop` implements `0x07B9` only for older descriptors with `CHARGE_LIMIT`; the GM5IXxA descriptor has `CHARGE_MODES` and no percentage path. This explains why neither the XMG Windows UI nor the TUXEDO stack showed a working percentage slider on this device – and why the physical B3 test remained necessary.
5. **Performance profile coupling.** TUXEDO uses `platform_profile`/`tuxedo_io` and CPU governor/EPP. On the E24, there was no `platform_profile`; the performance button acted directly in the EC and was invisible to Linux. The custom solution could therefore not simply hook into `platform_profile` but had to treat the EC modes and the later optional coupling to `power-profiles-daemon` separately.
6. **DMI gates and probe side effects.** The GM5IXxA DMI entry in upstream matches only `TUXEDO`; a `force=1` would even explicitly exclude charge limit and activate further untested features. TUXEDO drivers write additional registers during probe. Both paths were rejected; the custom solution uses exact DMI/BIOS/EC fingerprints and a custom allowlist module.

### 9.5 What the Comparative Analysis Meant for the Research

The TUXEDO and upstream sources were **no substitute for physical validation**, but an indispensable compass:

- They provided register meanings and plausibility checks for `0x07A6`, `0x07B9`, `0x07C5`, `0x07C6`, `0x0741`, `0x0F00–0x0F5F`, and the duty scaling `2 × percent`.
- They showed what safe table initialization can look like (set split, write table, enable last) and what errors historical drivers had.
- They documented DMI/feature detection and the danger of probe writes.
- They made architecture differences visible: XMG E24 firmware regulates fans autonomously and uses ITE HID for RGB; TUXEDO regulates fans in userspace and uses EC RGB in some cases.
- They helped classify our own measurement results: Matching register addresses increased confidence; divergent behavior (e.g., `0x046B`, `0x07D0`, table layout) was marked as model-/firmware-specific and physically checked.

---

## 10. Source Reconciliation and Validation Cascade

### 10.1 Source Matrix of Central Findings

| Finding | Static Sources | Dynamic/VM Sources | Independent Reference | Measurements on Device | Status |
|---|---|---|---|---|---|
| EC access via `INOU0000` `ECRR`/`ECRW` | Windows driver, ACPIDriverDll | binds `INOU0000`, calls in trace | live AML, upstream | T2/T3 probes, modules | confirmed |
| `ECRR`/`ECRW` without address check/delay | live AML disassembly | – | upstream mentions 6 ms caller delay | kernel allowlist necessary | confirmed |
| `0x0741` bit 0 = ownership/manual | Windows constants/methods | start RMW `current\|1`, clear last | AML/upstream/TUXEDO | read-only `0x04`, P2a `0x04→0x05→0x01→0x00` | confirmed |
| `0x07A6[5:4]` = charging profile; volatile without ownership | Windows metadata | profile RMW in trace | upstream/TUXEDO | P1 reversion; P2b/Phase 40 with ownership | confirmed |
| `0x07B9[6:0]` = CGLM, but no hard 80% stop | AML, Windows, upstream | 0 accesses in VM | upstream warning | B3-1/B3-2: taper ~1.05 A, still `Charging` | semantics partially open; blocked in production |
| `0x07D0` = lower threshold? | Windows constant only | 0 accesses | not present in open source | always `0x00`, never written | unresolved/forbidden |
| Fan table `0x0F00–0x0F5F`, split `0x07C5[7]`, enable `0x07C6[2]` | Windows metadata | init/SET/profile sequences | TUXEDO/upstream layout | zero table; P2c error without split, P2c/P2d success | confirmed |
| XMG table mapping (shifted UpT/DownT) | vendor JSON + UI | test values in trace | TUXEDO layout only as reference | P2d7–P2d9A downward transitions; P39F hysteresis | confirmed |
| Autonomous firmware temperature regulation | – | one-time table write | – | P2d7/8/9A: 0 host writes during transitions | confirmed (downward + CPU hysteresis); upward details open |
| Fan boost `0x0751` bit 6; `0x0767` not needed; `0x0768` status | Windows constants | UI toggle writes bit 6 | upstream | FB1, FB2a, product T1/T2 | confirmed |
| `0x046B` = PL2L; second fan `0x046C/0x046D` | live AML vs. Windows conflict | – | upstream | F2 | confirmed |
| `0x04A2` battery temperature | Windows constant | 0 accesses | unclear TUXEDO note | raw values inconsistent | unresolved |
| RGB path ITE `048d:600b` | Windows constants/PDB | UI metadata | TUXEDO ITE driver (other models) | T1/T5a, B0/B1, USB passthrough, effects/UserMode/music | confirmed; NVRAM save open |
| TUXEDO DMI/force unsuitable | upstream/TUXEDO code | – | `modinfo` aliases | never loaded/forced | confirmed |
| Firmware image not extractable | AFU analysis | – | – | live ACPI capture as alternative | negative result, accepted |

### 10.2 How One Finding Led to the Next

The research direction was not a linear checklist but a chain of course corrections triggered by contradictions:

**Battery chain:** Static analysis provided `0x07B9` as the obvious charge limit. The first physical test was aborted due to a single thermal spike; investigating this abort led to the discovery of the high monitoring overhead and to differentiated temperature monitoring with a persistent read-only telemetry module. The second B3 test showed that `0x07B9=0x50` does not produce a hard stop. The TUXEDO/upstream analysis brought `0x07A6` as the native profile into focus. The P1 test without ownership failed due to immediate reversion. The Windows VM provided the ownership sequence `0x0741 |= 1` before `0x07A6`. This led to P2a (ownership alone), then P2b (ownership + profile), and finally the complete charging curves in Phase 40/40B. These refuted the original assumption of a measurable Eco throttling: All profiles showed the same 80% current step. The result – native profiles functional, percentage limit not available – was only possible through this entire chain.

**Fan chain:** The Windows trace showed the pattern "write table, enable last", but physical capture without write access yielded a completely zero-filled table. The first P2c attempt failed due to the missing split bit and wrong row assumptions. The correction with TUXEDO universal layout and correctly set `0x07C5` bit 7 made both fans controllable for the first time. The recurring post-restore stops of the second fan prevented a premature "immediately restored" claim and led to separate states for immediate, delayed, and unqualified cooling. The fixed profiles showed independent CPU/GPU channels and the possibility of in-place updates. Native curve observation with zero host writes established firmware autonomy. The upward transition initially failed due to insufficient load, then a threshold equality, and finally a safety abort; only the later staged E-core load and the v4 profile completed the CPU hysteresis. Each stage built on the previous one.

**RGB chain:** The first physical tests were limited to `0x88` and brightness 0/8. The static hope for a simple color protocol shattered on the white observation: `FFFFFF` appeared pink while primary and secondary colors were correct. Isolating the commands and the Windows UserMode LUT showed that the normal color protocol transmits unchanged and only the UserMode path replaces five exact values. The decisive breakthrough came only through real USB passthrough of the unchanged Windows software to the real keyboard: The complete feature/OUT traffic became visible. The music function was initially misinterpreted as a scalar level; the realization that `usbmon` text output showed only 32 bytes led to binary recording and the correct 64-byte planar row. Exact replay confirmed the protocol; the PipeWire `object.serial` correction made the audio chain functional.

### 10.3 From First Finding to Hardware Test

For new hardware functions, I proceeded in several steps:

1. **Read accesses:** First registers were read, differences between sources documented, and a reproducible baseline state captured.
2. **Static and comparative analysis:** Windows metadata, live AML, TUXEDO/upstream code, and vendor JSON were checked for matches and contradictions.
3. **Dynamic VM simulation:** The original program or custom test code worked against a passive EC model to observe orders, addresses, and data formats.
4. **Offline implementation and tests:** The new code was developed with unit tests, C harnesses, and fault injection, initially without hardware access.
5. **Non-activating integration:** Modules were loaded, bound, addressed via sysfs, and unloaded again without triggering an EC write access. This found loader, permission, protocol, and recovery errors before registers were changed.
6. **Single, limited physical experiment:** Only one clearly defined operation with a fixed allowlist, time/write budget, independent watchdog, and abort criteria.
7. **Independent verification and archiving:** After each operation, registers, telemetry, cooling, and logs were checked; raw data and hashes were archived, deviations classified. On errors, there was no automatic repetition.

This cascade explains why many software errors (e.g., `finit_module` EFAULT, short write, bool truncation) were found before or without hardware effect – and why the few hardware errors that occurred could be safely caught.

### 10.4 Resolved Contradictions and Open Questions

**Resolved:**

- `0x046B` was annotated in Windows metadata as the second fan byte; live AML showed `PL2L`; F2 confirmed the second fan at `0x046C/0x046D` and `PL1L/PL2L` at `0x046A/0x046B`.
- `0x07A6` without ownership initially seemed to "work" (module readback `0x21`) but was refuted by independent telemetry; the VM provided the ownership explanation, P2a/P2b confirmed it.
- Eco seemed to halve the charging current at 80% (Phase 40); the complete High baseline in Phase 40B showed the same current step and refuted the Eco-specific attribution.
- The 96-byte fan table was physically `00×96`, but in the VM mock `0xFF`/`0xFE`/`0x00`; the discrepancy was explained as mock initialization and not adopted as firmware default.
- The Windows drivers seemingly converted method names incorrectly (`BRMM` etc.); the big-endian packing into AML namesegs (`MMRB` etc.) resolved the contradiction.
- The Windows VM showed no `0x07B9`/`0x07D0`; the static metadata existence was thereby not invalidated but classified as "path not used in this E24 instance".

**Remained open:**

- exact semantics of `0x07B9`/`0x07D0` on this EC revision,
- cause of the residual current under Balanced/Eco at `Full`,
- exact fan comparison operators, filtering, and sensor source,
- causal cause of the transient secondary fan stop after restore,
- meaning of the foreign bits at `0x07C5`/`0x0741`,
- battery temperature raw value `0x04A2`,
- RGB NVRAM storage behavior and complete byte semantics of some RGB commands,
- original Windows music algorithm.

---

## 11. Hypotheses, Failed Attempts, and Technical Breakthroughs

This section describes the most important detours and turning points on the physical side. Precisely the failed assumptions explain why the later architecture looks the way it does.

### 11.1 Battery: Why the 80% Charge Stop Does Not Work

#### Attempt B3: `0x07B9 = 0x50`

The obvious hypothesis was: `0x07B9` contains the upper charge limit in percent; writing `0x50` (80) should stop charging at 80%, and `0x00` should release it again. A minimal kernel module limited to exactly this one address was designed.

The first confirmed attempt (B3, 18 December) wrote `0x50` once and was aborted shortly afterward by the safety policy: A thermal zone reported `96.0 °C` against a threshold of `90.0 °C`. At that moment the automatic recovery still had a software bug (uninitialized restore flags), so it was manually checked and `0x07B9 = 0x00` confirmed. The battery continued charging.

The subsequent root cause analysis was instructive:

- Temperatures showed recurring short spikes up to 98/99 °C at low package power, with considerable deviations between `coretemp` and `x86_pkg_temp` (up to 35 °C).
- The old monitoring setup with repeated module loading/unloading consumed about **48% of one CPU core**. This was a significant disturbance for the measurement.
- An Intel i9-14900HX with 100 °C Tjmax reacts quickly to short turbo spikes; individual 1 s spikes are not automatically a cooling failure.
- At the same time, the threshold could not simply be raised. The solution was a **differentiated policy**: immediate abort at 100 °C or `crit_alarm`, 98 °C for at least 1 s, 95 °C for 5 s, 90 °C for 20 s, sensor discrepancy from 20 °C for 1 s; isolated short deviations are logged as warnings.

A new approach with a persistent read-only telemetry module reduced monitoring overhead to about 0.6–1.1% of a core. In parallel, a thermal reference benchmark was run: Even **one** simple CPU busy loop with only 3.5–4.9% total load and 31–35 W package power drove the hottest cores to 94–97 °C within the first second and held them there for about 20 s – under Power Saver, Balanced, and Performance alike. Fan speed only began to rise after 2.7–3.7 s, reached 50% of the ramp after about 11 s and 90% after about 19–20 s. The package throttle counter rose by 1,894–2,095 events. That was a strong argument that software thermals must remain safe through conservative, staged limits rather than whitewashing.

The second B3 attempt with `0x07B9 = 0x50` started at 76% charge. The battery charged at ~2.07 A up to 80%. Then **no physical charge stop** occurred: The current fell to about 1.02–1.05 A, the status remained `Charging`, and UPower continued to report charging power. After a 120 s wait without stop, the supervisor aborted; recovery wrote `0x07B9 = 0x00`, and the battery then charged to 81% and beyond. There were only two `0x07B9` write accesses in total.

**Conclusion:** `0x07B9 = 0x50` is not a hard 80% charge stop on this E24/EC 1.23. Whether the firmware uses a taper/hold semantic, requires another condition, or interprets the value differently remained open.

#### Attempt P1: `0x07A6` without Ownership

Next, the native charging profile came into focus: `0x07A6` bits 5:4, High Capacity `00`, Balanced `01`, Eco/Stationary `10`. The P1 attempt wrote once `ECRW(0x07A6, 0x21)` – that is Eco with bit 0 preserved – **without** setting ownership.

The module immediately read back `0x21`. But independent telemetry never saw the profile: At timeout, it was `0x01` again. Timing analysis indicated that the reversion very likely occurred within the first fractions of a second after the write. No ACPI, WMI, kernel, or userspace event correlated with it.

The VM traces provided the decisive hint: The Windows Control Center sets `0x0741 |= 0x01` first at startup. Hypothesis H1 was therefore: **The firmware accepts and maintains `0x07A6` only while ownership is active.** That was plausible but not yet proven.

#### P2a: Ownership Alone

The first physical P2a run initially failed due to two software errors that had nothing to do with hardware:

1. The protected module loader passed a NULL pointer as the parameter string to `finit_module`; the kernel responded with `EFAULT` (errno 14) before any module ran.
2. After the fix, a sysfs return value error occurred: The parser trimmed line breaks from the buffer and then returned the shortened length; the supervisor treated that as a short write.

After both fixes and renewed validation, the actual P2a attempt succeeded: `0x0741 0x04 → 0x05`, observation `0x05 → 0x01` (firmware cleared bit 2), masked release `0x01 → 0x00`. Ownership was thereby confirmed as a controllable state.

#### P2b and the Battery Euphoria

P2b-1 showed: Under ownership, `0x07A6 = 0x21` remained stable over the observation period; reverting to `0x01` succeeded; ownership was released last. The charging observation, however, was aborted by a thermal alarm.

P2b-2 ran for about 230 s until another thermal signal (CPU package 97 °C while other sensors were normal and the throttle counter jumped) led to an abort. Kernel recovery worked correctly: first profile `0x07A6` back, then release ownership. In this window, at 80%, the same current step from ~2.07 A to ~1.02 A occurred. Euphoria would have been misplaced here – because a comparison with archived **unrestricted** charging processes showed the same step at `0x07B9 = 0x00` and High Capacity. The attribution to Eco was therefore not tenable.

#### Phase 40/40B: The Complete Measurement

Only the complete charging curves across all three profiles brought clarity:

| Profile | Observed Range | Course | Finding at End |
|---|---|---|---|
| High Capacity (`0x07A6`: `00`, raw `0x01`) | 73 → 100% | below 80% ~2.040 A; at 80% transition to ~0.99–1.02 A; then taper to 100% | at 100% `Full`, 0 mA, 16.560 V |
| Balanced (`0x07A6`: `01`, raw `0x11`) | 74 → 100% | below 80% ~2.074 A; at 80% transition to ~0.85–1.05 A; 80–89% ~1.02–1.05 A; taper analogous | `Full`, but ~306–340 mA residual current/trickle |
| Eco (`0x07A6`: `10`, raw `0x21`) | 74 → 95% + 95 → 100% | below 80% ~2.074 A; at 80% transition to ~1.02–1.05 A; taper 80–95% analogous; topoff 95–100% from ~646–748 mA falling to ~306–408 mA | `Full`, ~306 mA residual current |

All three runs: `charge_full = charge_full_design = 6.4 Ah`, 0 cycles, battery alert 0, no jump of the display to 100%, no capacity rescaling, **no hard stop at 80%**.

From this followed the final, uncomfortable conclusion:

- Native profile control via `0x07A6` works technically reproducibly under ownership, readback, and recovery.
- The profiles show **no measurable limitation of charging current or capacity** up to 100% compared with High Capacity on this E24/EC 1.23. The only observed difference is a residual current at `Full` for Balanced/Eco (~306–340 mA) versus 0 mA for High. The firmware algorithm behind this is unknown.
- The percentage path `0x07B9` remains blocked; `0x07D0` and NVRAM are forbidden.
- The originally desired freely adjustable charge limit is **not available** on this device. The application explicitly displays this as "Unsupported / Blocked" and offers no percentage slider.

A successful register access is not yet proof of an effective charge stop. That is why LCC contains no percentage slider for this device.

### 11.2 Fans: From Zero Table through the Split Trap to the Autonomous Firmware Curve

#### The First Trap: A Table of Zeros

Read-only capture of the fan table area yielded 96 zeros. A naive approach would now have "initialized" this area and activated custom control. That would have meant confronting the firmware with temperature thresholds of 0 °C and duty values of 0% – a potentially dangerous state. The rule from the beginning was therefore: **never activate an incomplete or zero-filled table.**

The Windows traces provided the expected basic pattern: set ownership, set split, write table (while custom control is disabled), activate custom control last. The reversal on restore: first deactivate custom control, split back, clear/reset table, release ownership last.

#### The First P2c Attempt Fails

The first P2c attempt wanted to write a 100% cooling table. On activation, the second fan immediately collapsed: from about 2,601 RPM to 927 RPM at PWM 0. The protection triggered correctly and restored everything.

The analysis found two causes:

1. **Split bit missing.** `0x07C5` bit 7 (value `0x80`) was not set; the initial value `0x20` remained unchanged. In this mode, the written CPU/GPU tables were apparently not used by the firmware as expected.
2. **Wrong row layout.** The assumption about the order of start/end temperatures and duty columns did not match the actual XMG behavior. The universal table known from the TUXEDO driver with 16 rows, one wide row, and 15 fallback rows at 100% was the better reference but had to be correctly translated into the XMG semantics.

The revised P2c run with split `0x20 → 0xA0`, complete 96-byte table, and subsequent enable `0x07C6 0x00 → 0x04` worked in the active window:

- Both fans rose symmetrically from ~2,610 RPM/PWM 70 to **5,765 / 5,734 RPM at PWM 200/200**.
- The state was maintained for 120.59 s; 49 observation samples, 17 table checks, no alarms.
- Temperatures were EC 55–67 °C, CPU package 54–63 °C, and GPU 45.7–54.0 °C.
- 198 ECRW write accesses corresponded exactly to the planned pattern.

#### The Recurring Puzzle After Restoration

After regular restore, a recurring phenomenon appeared in many runs: The first probe after returning to automatic showed `PWM 0` and falling speed for the second fan, while the first fan was still coasting down at high speed. The protection initially evaluated this as `secondary_fan_drop` and aborted post-observation.

The cause remained open at first:

- Passive cooling was enabled in the BIOS; the firmware may stop fans at very low temperatures. The software limit of 50 °C was a conservative assumption, not a firmware contract.
- But the observed state was asymmetric: one fan at 5,500 RPM, the other at 0 RPM, at EC 55 °C and CPU 54 °C – not simply "both off when cold".
- Later read-only observations showed that the second fan often restarted autonomously after some time, typically in the GPU ~49–50 °C range. In one precisely observed event: `PWM 50 / RPM 0` at GPU 49.93 °C, physical rotation 2.985 s later at GPU 49.99 °C.
- Disabling passive cooling in the BIOS did not eliminate the pattern.
- In 12 such events, the second fan eventually began to turn again; however, the exact cause – temperature/state-dependent firmware policy, hysteresis, zero-table effect, or timing – remained **not causally proven**.

For the application, this resulted in the following requirements for cooling assessment:

- A **commanded stall** (`PWM > 0` and `RPM < 300` over at least three consecutive samples) remains a hard error.
- A transient secondary standstill with autonomous restart is tolerated only if fresh telemetry, state invariants, no unexpected writes, and a sufficient rotating observation distance are present.
- Immediate automatic restoration is not claimed as guaranteed; the states "immediately verified", "delayed independently verified", and "not qualified" remain separate.

#### Fixed Duty Values and Independent Channels

After the safe basis, controlled fixed profiles followed:

- **80:80**: Both fans reached PWM raw value 160/160 after about 35.5 s and held it stable; RPM about 4,856–4,889.
- **60:80** and **80:60**: The first fan follows the CPU column (`0x0F20`), the second the GPU column (`0x0F50`). The channels are independently controllable; the assumption "both always equal" was thereby refuted.
- **In-place update**: Starting from 60:80 to 80:80, only the 47-byte CPU block was written during active custom control; 245 ECRW writes, of which only the planned change at `0x0F20`. The first fan reached PWM 160 after 13.56 s. The reverse direction 80:80 → 60:80 also worked in a controlled manner; the transition began after 3.732 s, the target value was reached at 13.58 s. Thus the conservative "disable → write 96 bytes → enable" rule was recognized as a **research boundary**, not a mandatory firmware requirement – the Windows reference does it in-place as well.

#### The Native Curve: Temperature Regulation by the Firmware

The actual breakthrough for fan control was the discovery that a correctly encoded table does not simply play fixed duty values but that the EC firmware evaluates the temperature thresholds itself. The first downward transitions confirmed on the device (P2d-7 to P2d9-A) showed:

- **GPU channel (P2d9-A):** Start at PWM raw 180 (90%), transition at candidate value `0x044F` from 46 to 45, ramp `180 → 176 → 168 → 160` over 5.27 s, plateau at 160 over 62 samples/153.8 s.
- **CPU channel (P2d9-A):** Transition when `0x043E` first showed 55 °C (configured `DownT = 56`), ramp `180 → 179 → 169 → 161 → 160`, stable target value after 4.6 s, plateau 46 samples/113.6 s.
- **Zero host write accesses** during the entire observation windows.
- The correlation of the GPU candidate `0x044F` with the NVIDIA temperature was r ≈ 0.995; the difference was about 1.0–2.6 °C. However, the exact firmware sensor and units remained unresolved – `0x044F` is a strongly correlated candidate, not a proven measurement.

The upward direction proved experimentally difficult:

- A 5% load attempt on one core (P2d9-B) did not measurably raise the EC temperature and triggered no transition.
- An adaptive calibration with 24 physical cores at 100% for about 30 s produced an EC increase of ~3.4 °C at ~28–29 W RAPL.
- With `UpT = 58`, this load attempt reached exactly 58 °C in four samples but triggered **no** upward transition (equality instead of exceeding).
- With `UpT = 57`, the existing safety threshold `temp_upward_trend` aborted after 6.255 s when the system zones rose from 55 to 56 to 57 °C. The attempt is a documented safety abort, not a firmware failure.

Only with a later staged E-core workload and the profile `diagnostic_xmg_v4_cpu64_60` (CPU `UpT 64`, `DownT 60`) did the complete proof succeed in the same custom session:

- Start on lower plateau `raw 160` at EC 59–60 °C.
- After staged load: upward transition at EC 66 °C (still no transition at 64 °C), ramp over 5.41 s to `raw 180`, six stable upper samples.
- After load ends: downward transition at EC 59 °C (still `raw 180` at 60 °C), ramp over 6.38 s to `raw 160`, ten stable lower samples.
- Throughout the 211 observation samples and both transitions, the ECRW counter remained constant at 99.

Remaining open: The exact comparison semantics (`>` versus `>=`, `<` versus `<=`) were not discriminated down to individual degrees; the GPU channel was not examined in the same completeness for hysteresis; the upper plateau phase was short at about 2.7 s.

# 11.3 RGB: From Static Conjecture to Real Windows Protocol Recording

Keyboard backlighting was the first area where, early on, only read-only or very narrowly limited active tests were possible—and at the same time the area where static conjectures led astray for the longest time.

#### Early Milestones

- **T1:** The status query `0x88` via HID Feature Report worked physically. Response: `80 22 03 00 00 00 00 00`.
- **T5a:** The brightness level `0x09` was verified for the values 0 and 8: initial state, setting to 8, 5 s hold, exact return to 0. The feedback after setting showed the expected change; the physical test confirmed the brightness change.
- Further brightness levels, colors, and effects remained locked at first because the original color/effect could not be read via `0x88` and thus could not be safely restored.

#### The White Baseline Surprise

Attempts to establish a known white baseline ran into a stubborn phenomenon:

- A composite Stage-C0 attempt with three write commands (color, effect, brightness) produced **pink/light magenta** light instead of white. Because three commands were grouped, the cause could not be isolated.
- The subsequent single-command discovery wrote seven colors in isolation: red, green, blue, yellow, magenta, and cyan were confirmed as correct; **only white (`FFFFFF`) appeared pink**. A simple channel swap was thus ruled out.
- The Windows software sends white on the normal color path `0x14` unchanged. Only the **UserMode path** has a discrete lookup substitution for exactly five input values:

| Requested | Transmitted to HID |
|---|---|
| `(255, 255, 255)` | `(125, 255, 185)` |
| `(255, 165, 0)` | `(255, 125, 0)` |
| `(255, 255, 0)` | `(210, 255, 0)` |
| `(0, 255, 255)` | `(0, 130, 255)` |
| `(0, 0, 255)` | `(0, 20, 255)` |

Neighboring values remained unchanged. This is a discrete substitution, not a continuous calibration. As an optional, hardware-specific white preset, `(155, 255, 140)` was additionally observed, which appeared white in the test. The actual cause (LED channel balance, controller behavior, host compensation) was not conclusively clarified; the application therefore treats the correction as an empirical, optional E24 preset and not as universal color calibration.

#### The Real Protocol: Windows with Physical USB Passthrough

The decisive step was to let the original Windows software in the VM access the real `048d:600b` keyboard directly via USB passthrough and to capture the USB traffic with `usbmon`. A purely virtual FunctionFS endpoint had previously failed because it supplied only one interface and a wrong `0x80` response—the original software did not recognize the keyboard as `MEZone_3p1nd_102`.

With real hardware, the complete wire protocol emerged:

- Feature commands are exactly 8 bytes; under Linux hidraw a leading report ID byte `0x00` is added (9-byte feature buffer, 65-byte output buffer).
- Probe: `80 00 00 00 00 00 00 00`; response `80 22 03 00 00 00 00 00`.
- Brightness: `09 02 BB ...` with `BB ∈ {0, 8, 22, 36, 50}`.
- Color: `14 00 ZZ RR GG BB 00 00`, slot `ZZ = 1..8`.
- Effect: `08 02 EE SS BB DD 00 00`; `EE` = effect ID, `SS` = speed, `BB` = brightness, byte 5 a separate parameter (`0x08`), **byte 6 the direction** (for wave `01` right, `02` left, `03` up, `04` down). Earlier assumptions that direction lay in byte 5 were wrong.
- Commit for normal effects: `12 00 03 00 00 00 00 00`, followed by a 64-byte zero OUT.
- UserMode: `08 02 33 00 BB 00 00 00`, `12 00 00 08 00 00 00 00`, then 8 × 64 bytes = 512 bytes = 128 slots × 4 bytes `[00, R, G, B]`.
- The twelve effects have their own IDs: Single `01`, Breathing `02`, Wave `03`, Reactive `04`, Rainbow `05`, Ripple `06`, Marquee `09`, Raindrop `0A`, Aurora `0E`, Gaming `15`, Spark `11`, Music `22` + `33`, plus UserMode `33`.
- The logical mapping of the 126 slots: `row = ID // 21`, `col = ID % 21`, `slot = col × 6 + (5 − row)`.
- Physically confirmed were 116 non-contiguous key IDs: 0–101 plus 14 further above 101 (`102`, `105`, `107`, `108`, `109`, `112`, `115`, `117`–`123`). Ten logical IDs (`103`, `104`, `106`, `110`, `111`, `113`, `114`, `116`, `124`, `125`) are unassigned; 126/127 are padding.

#### The Music Mode and the 32-Byte Trap

The music function was a puzzle for a long time. The Linux implementation initially sent `26 00 LL` with an audio level on suspicion, followed by a 64-byte packet of zeros. The keyboard remained dark.

The cause was a mixture of misinterpretation and a tool artifact:

- The text output of `usbmon` showed only the first 32 bytes of a 64-byte packet. As a result, the Windows packets also looked like zero packets.
- A complete binary recording showed: Windows sends per line `26 00 RR` (`RR = 0..5`) followed by a **non-zero** 64-byte packet with planar color encoding `[Pad, 21 × blue, 21 × green, 21 × red]`. 394 of 565 packets were non-zero; the visible bytes lay exclusively in the last 21 positions.
- An exact replay of the recorded Windows sequence on the real Linux keyboard worked in the test. The Linux binary recording matched the Windows data in all 1,144 replay events.
- An orientation check showed: logical row 0 is the bottom physical row, row 5 the top; column 0 left, column 20 right.
- The PipeWire path additionally failed because `wpctl inspect` supplied a node ID (46), but `pw-record` needed the `object.serial` (60) of the default sink. After correct resolution and a `stdbuf -o0`/`--latency 20ms` invocation, capture latency dropped to an average of 0.055 ms; FFT computation took an average of 0.387 ms (max. 0.52 ms), and the update rate was about 43.9 Hz.

The Linux music visualization is explicitly an **independent implementation**, not a reconstruction of the Windows audio analysis: a seven-band FFT spectrum (48 kHz, mono s16, Hann window, FFT 2048, hop 1024, 45 Hz update, bands 20–60 to 8–16 kHz) with optional RMS volume meter. The microphone fallback is excluded; only the output monitor of the default sink is used.

---

## 12. Physical Validation on the XMG FUSION E24

The following overview orders the most important measurement series by domain. All values were observed on the specific E24/BIOS `N.1.07A08`/EC `1.23` state.

### 12.1 Thermal Reference and Sensor Behavior

Before the development of the safety mechanisms, the thermal behavior of the notebook was investigated under various load conditions. Particular attention was paid to short-term temperature peaks, fan response time, and deviations between the available sensor sources.

| Investigation | Measurement results |
|---|---|
| Idle | CPU package 62–64 °C, GPU 54.2–54.6 °C, RAPL approx. 10–11.5 W, fans approx. 2,600 RPM, PWM raw values 70/70 |
| Simple busy loop (3.5–4.9 % total CPU load) | Package power 31–35 W, individual CPU cores reached 94–97 °C within the first second. The load was maintained for about 20 seconds. Comparable behavior under all three Linux power profiles. |
| Thermal throttling during 20 seconds | Increase in throttling counters by 1,894 to 2,095 events and throttling time by 5.4 to 6.2 seconds. No critical temperature alarms. |
| Fan response time | First increase after 2.68–3.70 seconds, 50 % fan power after approx. 11.2–11.7 seconds, and 90 % after approx. 18.7–20.2 seconds. |
| Deviations between sensors | Temperature differences of occasionally up to 35 °C between `coretemp` and `x86_pkg_temp` or the thermal zones. Individual temperature peaks of 96–99 °C even at low power draw. |
| Resource consumption of temperature monitoring | Original monitoring with repeated loading and unloading of the kernel module (`insmod`/`rmmod`): approx. 48 % of one CPU core. Revision with a permanently loaded, read-only kernel module: 0.6–1.1 %. |

The measurements showed that individual CPU cores can reach high temperatures within a very short time even at low total load, while the fans react with a significant delay.

These observations flowed directly into the development of the safety mechanisms. The hardware-side protective functions and thermal throttling remain active independently of the software control. The additional monitoring distinguishes between short-term temperature fluctuations, persistent anomalies, and critical states.

During the investigations of the battery charge profiles, the polling interval of the temperature sensors was later shortened to 500 milliseconds. Persistent deviations between `coretemp` and `x86_pkg_temp` are recorded as a warning. Exceeding defined temperature limits or the occurrence of critical hardware events continues to lead to abortion of the respective operation.

### 12.2 Fan Boost

| Feature | Observation |
|---|---|
| Physical button (FB1) | WMI event `0xD2`; `0x0768 0x00 → 0x04`; `0x0751 0x10 → 0x50`; PWM 90 → 200; main fan 3,276 → 5,659 RPM; second fan 3,297 → 5,674 RPM; `0x0767` remained 0; PL1L/PL2L unchanged |
| Software FB2a | RMW only on `0x0751` bit 6; status ack ~200 ms; WMI event `0xD2`; 5.13 s hold time; then `0x50 → 0x10`, status `0x00`, fallback to automatic with PWM ~1,865/1,822 RPM during decay |
| Insight | The trigger `0x0767` is not needed for software fan boost; writing to `0x0768` would be wrong because it is a status byte |
| Productive qualification (Dec 24) | T1 passed in native automatic mode; T2 with active custom curve: one RMW `0x10 → 0x50` produces PWM 200/200 and ~5,600 RPM; second RMW back to the unchanged curve including hysteresis; table remained byte-identical; boost cycle = +2 writes |

Fan Boost is thus one of the most clearly delineated functions: a single bit, a pure read-modify-write, a read-only status—and a clear case for "never write trigger or status."

### 12.3 Fixed and Native Fan Profiles

| Experiment | Result | ECRW balance |
|---|---|---|
| 100:100 (P2c revised) | Both fans PWM 200/200, peak 5,765/5,734 RPM, 120.59 s; restore registers verified | 198 (1 ownership + 1 split + 96 table + 1 enable + 1 disable + 1 split + 96 zero + 1 release) |
| 80:80 (P2d-2) | PWM 160/160 after ~35.5 s, plateau, RPM 4,856–4,889; turbo disabled during the test, then restored | 102 (99 entry + 3 restore) |
| 60:80 / 80:60 (P2d-3) | Independent channels; target values 120/160 and 160/120; CPU column follows main fan, GPU column follows second fan | 102 per run |
| In-place CPU updates (P2d-4/5) | 47-byte block, `0x07C6` remains active; 60:80 → 80:80 and 80:80 → 60:80; target PWM 160 in 13.56 s and 120 in 13.58 s | 245 per run, only the planned addresses |
| Fast Reentry (Phase 34B) | Identical retained table: 3 entry writes + 3 restore writes = 6; no table write; first cooling sample after 1.057 s | 6 |
| Known profile switch (Phase 37) | 99-write profile switch + 3 restore; asynchronous targets 120/160 reached in 20.7 s and 33.3 s | 102 |
| CPU hysteresis v4 (Phase 39F) | `raw160 ↔ raw180` autonomous; upward at EC 66 °C, downward at EC 59 °C; no additional writes during transitions | 99 + 3 = 102 |

### 12.4 Suspend, Reboot, Shutdown, and Hibernate

In addition to regular fan control, the behavior during process failures, system restarts, and various power states was investigated. The decisive question was whether the hardware can reliably return to automatic firmware control independently of the application's state.

#### System Service Failure

To simulate a blocked system service, its execution was interrupted via `SIGSTOP`. After expiry of the lease of about 15 seconds, the kernel watchdog independently restored automatic firmware control. After resuming the service via `SIGCONT`, the current hardware state was adopted without executing the recovery sequence again.

A forced process termination via `SIGKILL` with automatic service restart temporarily disabled (`Restart=no`) led to the same result. On subsequent start of the service, no fan profile was independently activated.

#### System Restart

After a restart, the kernel module was loaded without EC accesses. The system service also confirmed the automatic operating state without write accesses.

The subsequent activation of a fan curve from the completely emptied table required exactly 99 EC writes. After the regular return to firmware control, the counter stood at a total of 102 writes.

The previously retained fan table was no longer present after the restart. Instead, the expected zero table was found.

#### Full Shutdown

After shutting down via `systemctl poweroff` and subsequent manual power-on, the same balance of writes resulted.

When observing the cooling behavior, however, another effect appeared: the second fan temporarily stopped. PWM control was reactivated after 87.72 seconds, while actual rotation began after 88.757 seconds. In the previous investigation after a restart, rotation had resumed after only 10.487 seconds.

The cause of this significant time difference could not be conclusively clarified. The observation was therefore documented separately from the results of the actual fan control.

#### Suspend and Resume

A total of five successful suspend/resume cycles were performed with different configurations. These included tests with automatic profile restoration enabled and disabled, regular firmware control, and repeated sleep cycles.

After resume, an independent change by the firmware appeared: register `0x07C5` took the value `0x28`, with bit 3 set.

The implementation therefore accepts both `0x20` and `0x28` as permissible initial states. When enabling and disabling split mode, only bit 7 is changed via read-modify-write (`0x28 ↔ 0xA8`). The bit 3 set by the firmware is preserved.

The final write counters matched at 174 writes each.

#### Hibernate (ACPI S4)

To investigate the hibernation state, a dedicated swap file (`/swap.hibernate`) of 48 GiB was set up on the root filesystem. For this, `/etc/fstab` and the Dracut configuration for resume were supplemented and the initramfs rebuilt. The existing swap file `/swap.img` of 8 GiB remained unchanged.

Four complete S4 cycles were successfully performed.

Unlike suspend, after complete power-off in the S4 state the firmware reset the EC fan table to the zero table and register `0x07C5` to `0x20`.

For automatic restoration of a fan curve after hibernate, a delayed activation was therefore investigated. This waits for thermal stabilization of the system:

| Measurement source | Temperature threshold |
|---|---:|
| EC temperature | below 65 °C |
| Presumed GPU temperature value of the EC | below 75 °C |
| Host temperature | below 80 °C |
| Maximum wait time | 120 seconds |

Fixed fan power profiles are not activated with a completely emptied table. Native fan curves, by contrast, are restored via the complete activation sequence with 99 writes.

In the last S4 cycle, the EC temperature briefly rose to 72 °C after reactivation. The thermal protection mechanism used at that time reacted with three writes, restored automatic firmware control, and reported the safety state `fault_safe`. The subsequent explicit restoration succeeded.

The final write counters matched at 588 writes each.

#### Insights from the Sleep Cycles

During the first investigations, short-term EC temperature peaks between 70 and 80 °C occurred after waking. These predictably prevented immediate reapplication of the fan curve.

In addition, errors were found in the coordination between the sleep hooks and delayed profile restoration. Under certain conditions, a scheduled restoration attempt was deleted by a sleep hook without further action. In another case, a stale restoration job remained.

The corresponding flows were corrected and subsequently re-verified on the real device.

The investigations made clear that suspend and hibernate cannot be treated as identical system transitions. While certain register states are preserved or changed by the firmware during suspend, hibernate can lead to a complete reinitialization of the EC fan table. The restoration logic must therefore always take into account the actually encountered hardware state.

### 12.5 Validation of Keyboard Backlighting

After reconstruction of the HID protocol, the individual functions of the keyboard backlighting were verified on the real device.

- **Brightness:** All five brightness levels (0/8/22/36/50) were confirmed via HID write and read accesses. The previously determined initial value of 36 was restored after completion of the tests.

- **Lighting effects:** All twelve effect IDs and the UserMode were reconstructed from the Windows USB captures and subsequently tested with the native Linux implementation on the notebook.

- **Individual key lighting:** The determined 116 key IDs were manually assigned to the corresponding key labels. The graphical application uses a German ISO reference layout with 102 keys. The logical slot structure of the controller was also investigated.

- **Music visualization:** The line protocol was verified by complete playback of recorded HID sequences as well as targeted color, row, and column tests. Both the independently developed FFT-based music visualization and the alternative RMS level display were successfully tested on the notebook.

- **Storage of lighting settings:** The Linux application stores lighting profiles locally in JSON format. Write accesses to the controller's NVRAM do not occur. The permanent storage offered by the Windows application was deliberately not tested on the real hardware and is not supported by the Linux implementation.

- **Integration into the application:** In the first tests of the complete application, among other things the static lighting effect `Single` with the color value `#3366FF` and the individual lighting of the 102 assigned keys were successfully verified. Audio processing is started only upon explicit activation of the music visualization.

### 12.6 Battery Profiles: What Remains in the End

The complete curves (High, Balanced, Eco) were already described in Chapter 11.1. In summary:

- The profile bits are accepted under ownership, held, and confirmed via readback.
- After release of ownership, the firmware reverts to High Capacity within about 2 s.
- All three profiles showed the same charge curve up to 100 %: full charge below 80 %, current step at 80 %, taper, `Full`, 6.4 Ah, 0 cycles, no alert.
- Profile difference only in residual current at `Full`: Balanced/Eco ~306–340 mA, High 0 mA; the firmware algorithm behind this is unknown.
- A percentage charge limit is not available; `0x07B9` remains blocked, `0x07D0` forbidden, `0x04A2` raw value only.

This is sobering with regard to the original goal—but scientifically clean and decisive for product design.

---

## 13. Development of Safe Hardware Control

### 13.1 Why a Pure Userspace Solution Is Not Enough

The EC interface is attractively simple: `ECRR(addr)` and `ECRW(addr, value)` are just two ACPI methods. But precisely this simplicity is also the risk:

- The AML does not check the address.
- A wrong offset can land in an adjacent EC region.
- An incomplete table write with active custom control can put fan control into an undefined state.
- If the controlling userspace process fails, the firmware or kernel must independently return to a safe state.
- A thermal abort must not depend on the responsiveness of a GUI process.

The architecture therefore strictly separates:

1. **Policy and user interaction:** unprivileged GUI, explicit consent, display of selected vs. applied state.
2. **Privileged narrow helper:** allowlist commands, no generic EC/HID raw access, no shell invocation.
3. **Service:** manages sessions, profiles, persistence, and heartbeats.
4. **Kernel modules:** the only instance with EC write access; check fingerprint, allowlist, state machine, and readback; contain the independent watchdog.
5. **Firmware:** remains the authority for temperature control, charge policy, and hardware protection.

### 13.2 The Safe Write Cycle

```mermaid
sequenceDiagram
    participant U as User
    participant S as Fan Service
    participant K as xmg_fan_lifecycle.ko
    participant EC as Embedded Controller

    U->>S: Apply profile (explicit)
    S->>K: arm / activate / lease token
    K->>EC: ECRR(0x0741) fresh read
    K->>EC: ECRW(0x0741): set only bit 0
    Note over K: Lease + watchdog active<br/>independent of userspace
    K->>EC: 0x07C5 split set (bit 7 only, RMW)
    K->>EC: Write 96 table bytes<br/>while 0x07C6 = 0x00
    K->>EC: Readback + compare with target table
    K->>EC: ECRW(0x07C6, 0x04) enable last
    loop Heartbeat
        S->>K: Renew lease
    end
    alt Regular restore or timeout / error / thermal
        K->>EC: 0x07C6 = 0x00 (custom off)
        K->>EC: 0x07C5: revert bit 7 only
        K->>EC: Verify zero table or retained table
        K->>EC: 0x0741: clear only bit 0 (ownership last)
    end
```

The order is safety-critical:

- **When activating:** ownership → split → complete table (with custom control disabled) → readback → enable last. Never activate an incomplete table.
- **When deactivating:** custom control off first; then split and table; release ownership last. This way no intermediate state can arise in which an active custom rule points to a half-written table.
- **With retention:** Known tables can remain in the EC after a regular restore. Reactivating the same table then costs only 3 control writes (fast reentry). Switching from one known table to another known table costs 99 writes; introducing a zero table likewise costs 99 writes.
- **With unknown tables:** Fail-closed. No activation, no blind restore of unknown states.

### 13.3 Independence of Watchdog and Recovery

The kernel watchdog is not bound to the userspace process, a heartbeat thread, or a GUI status. After activation, a `delayed_work` timer runs with a finite lease (typically 5–30 s, default 15 s). If renewal fails to occur, recovery runs in the kernel:

- custom control off,
- split bit-selectively reverted,
- table verified or restored to the known/zero state,
- ownership released last,
- module reference released only after verified release and safe state.

With unclear hardware responses, the reference is held and an explicit review/fault state is reported. An `rmmod` is blocked via a self-reference as long as the module state is not safe. There is no silent forced unload and no automatic retry after unclear write errors.

### 13.4 Temperature and Cooling Protection

The safety limits are multilayered and were deliberately kept conservative:

- **Kernel/EC level:** EC temperature limits, GPU candidate, PWM/RPM plausibility, stall detection (`PWM > 0` and `RPM < 300` over three samples), readback/ownership checks.
- **Host level:** `coretemp` and thermal zones with immediate hard limit 95 °C, warning 80 °C with confirmation; kernel EC hard limit 70 °C, warning 65 °C, GPU candidate warning 75 °C.
- **Cooling observation after restore:** 1-s samples up to a maximum of 120 s; a transient secondary standstill with autonomous resumption is distinguished from a commanded stall.
- **Temporary thermal return (product version 2.0.0-15/16):** For a pure temperature event with demonstrably healthy hardware control, immediate switch to firmware automatic mode (3 writes); the profile target is retained. A return occurs only after continuous ≤ 78 °C for 30 s. On a second critical event or error, permanent fallback to firmware automatic mode follows. The mechanism was qualified with controlled injected thermal observation and real kernel/EC paths.

### 13.5 Examples of Safety Errors That Were Fixed

The safety architecture was not perfect from the start. Several errors had to be fixed during development:

- **B3 recovery:** Uninitialized restore flags prevented automatic return in the first abort; fix with tests.
- **P2a loader:** NULL `uargs` with `finit_module` led to `EFAULT`; fix: always valid NUL-terminated buffer, explicit `ctypes` types, architecture syscall number, error archiving.
- **Sysfs short write:** Parser truncated the return value; fix: original `count` preserved, parser works on a copy.
- **FB2a `expected_status`:** A `bool` type became `0x01` instead of `0x04`; activation started briefly, the watchdog rolled back safely. Fix: `u8`, polling of the readback response, state-based recovery without blind write.
- **Race in sleep hook:** A late `suspend_cancel` noop deleted a scheduled retry; fix: noop preserves the pending retry, real cancellation deletes it.
- **Battery sensor policy:** Too coarse a 4-s grid with persistence across gaps triggered aborts due to brief coretemp/zone discrepancies. Fix: 0.5-s evaluation, gap limit 1.25 s, discordance as warning; absolute limits remain fail-closed. A real 100 °C limit violation continued to abort correctly.
- **Policy study guard:** A check script mistakenly considered `0x0741 = 0x04` to be active ownership, although `0x04` is an accepted inactive state. The run stopped after one sample; the correction was tested offline. The failed attempt produced no new scientific data and was documented as such.

---

## 14. From Research Prototypes to Custom Linux Kernel Modules

### 14.1 The Research Modules

The first modules were deliberately small and specialized:

- **`xmg_probe`** for T2: exactly one `ECRR(0x0740)`, nothing else.
- **`xmg_probe_t3`** and fan/F2 variants: fixed allowlists of individual registers, one read per module load, exact DMI/BIOS/EC check, no write paths.
- **`xmg_ec_telemetry`**: a persistent read-only module with 34 fixed addresses, mutex, 6-ms spacing between reads, rate limit of 1 s, `trylock`, and root-only snapshot (0400). It delivered reproducible snapshots with average latency ~231–235 ms at minimal CPU overhead and replaced expensive loading/unloading for each measurement.
- **`xmg_ownership_recovery`**: ownership state machine with `arm`/`activate`/`trigger`/`disarm`, kernel watchdog, readback polling, one-shot recovery, and self-reference protection.
- **Battery modules** for B3 (`0x07B9`), P1 (`0x07A6`), and Phase 40 (`0x0741` + `0x07A6`), each with fixed commands and recovery.
- **Fan retained candidate** for exploring retained table, fast reentry, zero table entry, and later the productive `xmg_fan_lifecycle` line.

These modules were not "small tools for in between": the safety mechanisms that went into the product emerged from them.

### 14.2 The Kernel Module for Fan Control

The kernel module `xmg_fan_lifecycle.ko` performs no EC accesses on load. Initially only the required DMI, ACPI, and sysfs interfaces are checked. Automatic takeover of hardware control does not occur. Likewise, there are no module parameters via which arbitrary EC registers can be addressed.

The implementation is limited to a defined scope:

- **Permitted fan profiles:** The module uses an explicit allowlist of known profiles. These include the fixed fan power profiles `fixed_60_80`, `fixed_80_60`, `fixed_80_80`, and `fixed_100_100`, the diagnostic fan curves `diagnostic_xmg_v2`, `v3`, and `v4_cpu64_60`, the user-defined fan curve `custom_lcc_curve`, and the completely emptied fan table (zero table).

- **Initial state check:** Before taking over fan control, `verify_automatic` checks the current hardware state. Expected are active automatic firmware control, a known or completely emptied fan table, a split state of `0x20` or `0x28`, a custom state of `0x00`, inactive ownership, and valid telemetry data.

- **Controlled activation:** Takeover occurs via a lease token and explicit activation release (`arm`). After validation of the initial state, the intended write sequence is executed. The written values are then read back and the resulting hardware state is checked again.

- **Different activation paths:** Depending on the existing hardware state, the module distinguishes between reactivation of an already present fan table, a profile switch, and initialization from a completely emptied table. Reactivation requires only three EC writes, while a profile switch or initialization requires 99 writes.

- **Restoration of firmware control:** For regular return to automatic fan control, three writes to the control registers suffice. The fan table itself need not be changed. An independent watchdog in the kernel monitors the state even if the application or the responsible system service fails.

- **System transitions:** A power management notifier handles suspend, hibernate, and resume. Before transitioning to a sleep state, it checks whether the hardware is in a suitable state.

- **Error handling:** On unexpected hardware states, the module switches to the safety state `fault_safe`. Return to regular operation occurs via an explicit recovery sequence. Error states are not reset without prior checking.

- **Access restriction:** Status information is provided via a read-only sysfs interface. Write accesses to the control interface are reserved for root.

The actual temperature-dependent fan control remains entirely in the firmware even with user-defined fan curves. The kernel module handles controlled configuration, state monitoring, and recovery, but not the continuous calculation of fan power.

### 14.3 The Kernel Module for Battery Charge Profiles

The kernel module `xmg_battery_lifecycle.ko` follows the same safety principles as the fan module, but limits its writes to two EC registers:

1. `0x0741`, bit 0: takeover and release of ownership.
2. `0x07A6`, bits 5:4: selection of the charge profile via read-modify-write and the mask `0xCF`. All other bits, including bit 0 and bit 3, are preserved.

Additionally, every check verifies the registers `0x07B9`, `0x07D0`, `0x0704/0x0705`, and `0x0494`. Their values must show the expected state `0`. Writes to fan control registers, PWM values, or fan tables are not part of the battery module.

A peculiarity of the firmware appeared on release of ownership: after about two seconds, the charge profile independently returns to High Capacity. To keep Balanced or Eco permanently active, ownership must therefore be maintained.

For managing these states, the kernel module uses its own state machine:

| State | Meaning |
|---|---|
| `IDLE` | High Capacity is active, ownership is released. |
| `HOLD_ACTIVE` | The selected battery charge profile is held while the fans continue to be controlled by the firmware. |
| `FOREIGN_ACTIVE` | Ownership is held by the user-defined fan control. Changes to the battery charge profile occur in a coordinated manner via read-modify-write. |
| `SUSPENDED_HOLD` | Ownership was released for a sleep state or system transition. The desired charge profile remains noted for possible restoration. |
| `FAIL_CLOSED` | An unexpected state prevents further regular writes. Return to normal operation requires explicit recovery. |

The interaction between the battery and fan modules was investigated on the real device under various operating conditions. These included simultaneous operation of a user-defined fan curve and a battery charge profile, profile switches in both directions, and restoration of the battery hold after return to automatic fan control.

Further tests included service restarts, forced process termination via `SIGKILL`, disconnecting and reconnecting the power supply, suspend with reapplication of the charge profile, hibernate without reapplication, and system restarts with explicitly enabled profile restoration.

The behavior during thermal error states of the fan module was also taken into account. In this case, control first switches to the safety state `fault_safe`. After release of the error state (`fault-release`), the system service restores the desired battery charge profile within its state monitoring and returns the battery module to the state `HOLD_ACTIVE`.

### 14.4 Packaging and System Integration

The kernel modules are compiled via DKMS against the kernel headers of the respective system. This allows them to be rebuilt on kernel updates. Installation of the application and its system components is done via a Debian package.

During packaging, in addition to actual installation, the entire lifecycle of the application was considered:

- Existing manually installed kernel modules or systemd services are checked for possible conflicts. On conflicts, installation is aborted.
- The kernel modules are loaded via `modules-load.d` before the responsible system service starts.
- The system service is restricted via `ProtectSystem=strict`. Write accesses to the required sysfs control path are selectively enabled via `ReadWritePaths`.
- Separate system hooks handle suspend and hibernate as well as subsequent restoration of hardware control.
- Before an update or uninstallation, it is checked whether the hardware is in a safe state. On removal, only the hibernate configurations set up by LCC are reverted.
- The version specifications in Cargo, Debian changelog, packaging, DKMS, and Update Center are checked for consistency.

During update tests, a problem in handling damaged DKMS registrations also appeared. An orphaned registration in the format `version: broken` caused `dkms remove` to abort with exit codes 3 and 4.

The packaging logic was therefore extended to detect both regular and damaged registration entries. Orphaned entries are removed only after unambiguous assignment to the own package and verification of the version. Foreign DKMS registrations remain untouched.

---

## 15. Emergence of the Linux Control Center

### 15.1 From UI Prototype to Native Hardware Control

Development of the graphical application began with an independent prototype in Rust. The goal was to develop the user interface and its operating concepts initially independently of the hardware connection.

Already this prototype included eight areas: overview, cooling, keyboard backlighting, battery health, performance, profiles, settings, and diagnostics. These included an interactive fan curve editor, a graphical keyboard preview, display of battery data, and a German and English user interface.

The graphical interface is based on GPUI 0.3.0 and gpui_platform 0.3.0. The application completely avoids Electron, WebView, and web-based interface technologies such as HTML and JavaScript.

After development of the user interface, the previously investigated and tested hardware interfaces were integrated step by step.

Particular attention was paid to the following aspects:

- **Separation of user interface and hardware control:** The graphical application runs without root privileges. Privileged hardware actions are forwarded via a helper with a firmly defined command scope to the responsible system service or the protected RGB backend.

- **Real hardware data:** Telemetry comes from the available Linux and hardware interfaces. These include DMI, BIOS, and EC information, CPU and GPU temperatures, utilization, clock frequencies, package power, fan speeds, and PWM values. Battery data is obtained via `power_supply`, CPU turbo status via `intel_pstate/no_turbo`, and keyboard backlight availability via HID device detection.

- **Handling of missing measured values:** Unavailable data is displayed as such and is not replaced by zero values or simulated measurements. During an ongoing update, the last captured data set remains visible.

- **Granting of hardware control:** Before the first active hardware access, the user is informed about the associated interventions. Consent is tied to the respective version of the consent terms. After confirmation, the prerequisites for the requested hardware access are checked again before the original action is executed.

The following diagram shows the communication paths between the user interface, the privileged components, and the hardware.

```mermaid
flowchart LR
    GUI["lcc<br/>Rust/GPUI, unprivileged"] -->|"pkexec / polkit<br/>allowlist"| HELPER["lcc-helper.py<br/>root, defined command scope"]
    HELPER -->|"Unix socket"| SVC["xmg-fan-lifecycle.service<br/>hardware control coordination"]
    SVC --> FAN["xmg_fan_lifecycle.ko"]
    SVC --> BAT["xmg_battery_lifecycle.ko"]
    FAN -->|"ECRR/ECRW allowlist"| EC["EC / ACPI INOU0000"]
    BAT -->|"ECRR/ECRW allowlist"| EC
    HELPER -->|"Protected backend"| RGB["RGB backend<br/>ITE HID 048d:600b"]
    RGB --> HID["/dev/hidraw"]
    GUI -.->|"Read access"| SYS["/sys/kernel/.../status<br/>power_supply, hwmon, intel_pstate"]
```

Through this division, the graphical application remains separated from actual hardware control. Responsibility for EC accesses, state transitions, and safe return to firmware control lies with the system services and kernel modules provided for this purpose.

### 15.2 Application Feature Set

The research results flowed into the Linux Control Center for XMG (LCC). Version **5.1.11** is provided under the package name `linux-control-center-xmg` and is licensed under GPL-2.0-or-later.

The application includes the following functions:

- **Overview:** Display of device information, CPU and GPU temperatures, fan speeds, battery data, and system utilization as well as live diagrams for observing hardware behavior.

- **Cooling:** Automatic firmware control, native user-defined fan curves, predefined fan profiles, graphical fan curve editor, and Fan Boost. Saved settings and the actual hardware state are displayed separately. Automatic firmware control can be restored at any time.

- **Keyboard backlighting:** Interactive display of the German ISO keyboard layout with 102 keys, twelve lighting effects, individual key lighting, adjustment of brightness, speed, and effect direction, and music visualization via FFT spectrum or RMS level display. In addition, lighting profiles, JSON import and export, and automatic shutdown on inactivity with fade-out and reactivation on user input. Music visualization uses the system's audio output.

- **Battery health:** Control of the native charge profiles High Capacity, Balanced, and Eco as well as display of battery condition based on the ratio between current maximum charge capacity (`charge_full`) and original design capacity (`charge_full_design`). A freely selectable percentage charge limit is not supported.

- **Performance:** Display of CPU telemetry as well as enabling and disabling of CPU turbo via the native Linux interface `no_turbo`.

- **Profiles:** Create, edit, delete, save, and apply user-defined profiles.

- **Settings:** German and English user interface, selection of temperature unit, autostart, tray settings, restoration of hardware profiles after system events, optional hibernate setup, and management of permissions for hardware access.

- **Diagnostics:** Display of hardware and firmware identity, current system state, and available hardware functions. Diagnostic information and logs can be exported in JSON format.

- **System tray:** Native integration via StatusNotifierItem and DBusMenu with display of fan and charge profile, direct control of Fan Boost, and actions for suspend and hibernate. The integration supports GNOME AppIndicator including updating existing menu entries via `ItemsPropertiesUpdated`.

- **Update Center:** Automatic check for new versions at application start and every twelve hours thereafter. Manual checking is also possible. The function serves exclusively to inform about available updates; installation is left to the package manager.

- **Hibernate:** Optional setup of a dedicated swap file (`/swap.hibernate`) including the required fstab and Dracut configuration. Setup can be fully reversed without modifying existing swap files such as `/swap.img` or foreign system configurations. Changes occur exclusively at the user's explicit request.

### 15.3 Insights from System Integration

With the integration of the individual hardware functions into a common application, further problems appeared. These concerned less the reconstructed hardware protocols themselves than the interaction between firmware, kernel modules, system services, and the user interface.

- **Activation of fan control:** In an early integration test, activation by the kernel module could not be confirmed (`kernel_activation_not_verified`). The service automatically returned to firmware control without further EC writes or triggering a fault state. The application reported the error and aborted activation. In later revisions, integration was secured by further tests on fan control, Fan Boost, and restoration after system events.

- **Detection of hibernate state:** The regular status query without root privileges overwrote the hibernate state previously confirmed by the privileged helper every 1.2 seconds. The cause was missing read permissions on the initramfs. Status management was adjusted so that a verified state is no longer overwritten by an incomplete query.

- **Sizing of hibernate swap:** The original size recommendation effectively corresponded to a minimum size of 48 GiB. Instead of a fixed value, the later implementation considers the kernel's intended image size (`image_size`) and available RAM. The recommendation results from the larger of `image_size` and 40 % of RAM. The maximum selectable size is limited by RAM and available disk space, taking into account a reserve of 16 GiB.

- **Integration of the system tray:** At system start, unknown states were initially displayed that could persist despite later updates. The cause lay in D-Bus communication: While `LayoutUpdated` signals changes to the menu structure, GNOME AppIndicator requires the `ItemsPropertiesUpdated` signal to update existing menu entries. The implementation was adjusted accordingly and status management decoupled from the open application window.

- **Display of battery charge profiles:** A selected Eco profile could initially give the impression of being active on the hardware although the firmware had already returned to High Capacity after a restore. The user interface therefore distinguishes between the current selection, the saved setting, the last applied profile, and the state actually active on the hardware.

- **Identification of fan profiles:** After applying a predefined profile, its identity could be lost and `custom_lcc_curve` displayed instead. Assignment now occurs based on an exact match of the fan tables. Deviating tables continue to be treated as user-defined fan curves.

- **Interaction of Fan Boost and battery charge profiles:** With an active Eco profile, the battery module held EC ownership, causing the fan module to refuse activation of Fan Boost in automatic operating mode. The solution was a coordinated, temporary release and subsequent restoration of battery ownership. The already verified read-modify-write access to bit 6 remained unchanged. Additional EC register accesses were not required.

- **Display of actual hardware state:** During integration, remaining simulated data sources and placeholders from the original prototype were removed. The user interface now distinguishes between the selected fan curve, the actual hardware mode, Fan Boost, thermal safety fallbacks, and error states. Missing measured values are not replaced by artificial values.

System integration showed that functioning hardware control alone is not enough. Equally important is consistent state management across all involved components. In particular, the user interface must display the actual hardware state and must not derive it from saved settings or last executed commands.

### 15.4 Resource Consumption and Write Behavior

In addition to hardware control, the resource consumption of the application was also investigated. For this purpose, version 5.1.2-4 was measured on the XMG FUSION E24 in various operating states.

| Component | RSS | PSS | CPU utilization (one core) |
|---|---:|---:|---:|
| GUI (GPUI, Wayland, active telemetry) | 185–190 MiB | approx. 91 MiB | 0.79 % |
| Tray operation | approx. 21 MiB | approx. 18 MiB | 0.33 % |
| Fan service | – | approx. 24 MiB | 0.10–0.12 % |

During the measurements, no persistent writes by LCC were found with the user interface open, in tray operation, or with the fan service running alone. Nor did any LCC-related entries appear in the system journal during these measurement periods.

Writes for saving settings or during certain system events remain unaffected.

Fan control itself is performed autonomously by the firmware. Periodic writes to the Embedded Controller are therefore not required. The kernel module's watchdog merely monitors the lifecycle of hardware control via a lease and timer mechanism. A continuous PWM control loop in userspace is not necessary.

### 15.5 Compatibility Architecture and Limits

The final expansion stage replaces a global exact-DMI lock with a layered model:

- **Level A:** Platform/firmware identity from DMI, BIOS, and EC.
- **Level B:** Independent component detection (CPU performance interface, `hwmon`, EC dependency, ITE `048d:600b` HID descriptor).
- **Level C:** Feature status per function in Rust, helper, installer, services, and kernel modules.

States: **Verified Hardware** (exact E24 reference), **Experimental Compatibility** (same/related platform), and **Unknown Hardware Platform**. EC-active fan/battery functions remain locked outside the verified reference; RGB can be recognized as experimental on a matching single ITE controller but never activates EC fan/battery control. For related platforms such as `GM6IXxB_MB1` or `GM7IXxN`, there are only public indications of a common ODM family—no own physical qualification and no compatibility commitment.

---

## 16. Results, Limitations, and Open Research Questions

### 16.1 Results of Hardware Validation

The following overview summarizes the key results of the investigations and practical tests on the XMG FUSION E24.

| Area | Results |
|---|---|
| ACPI/EC communication | Identification of the interface `INOU0000`, the methods `ECRR` and `ECRW`, the 64-KiB memory window, and the 6-ms caller convention. Lack of range checking within the AML methods established. |
| Ownership | Reconstruction of the states of `0x0741`: inactive (`0x00`/`0x04`), active (`0x01`/`0x05`). Independent changes of bit 2 by the firmware observed. Masked state transitions and recovery successfully tested. |
| Fan Boost | Software-side activation and deactivation via bit 6 of `0x0751` by read-modify-write. No writes to `0x0767`; `0x0768` serves exclusively for status query. Works also with active user-defined fan curve. |
| Fan table | Reconstruction of the 96-byte table, the separate CPU and GPU channels, and the control bits in `0x07C5` (bit 7) and `0x07C6` (bit 2). Activation only after complete table transfer. Tests with 60, 80, and 100 % fan power, completely emptied table (`00×96`), and update of 47 bytes with existing table. |
| Native fan curves | Reconstruction of upper and lower temperature thresholds and associated fan power. Independent downward transitions of both channels without further writes by the operating system. CPU hysteresis fully investigated using diagnostic fan curve v4 (`raw160 ↔ raw180`). Temperature plateaus and spin-up behavior measured. |
| Lifecycle of fan control | Re-takeover with three writes, profile switch or initialization from an empty table with 99 writes, and return to firmware control with three writes. Kernel watchdog tested under `SIGSTOP` and `SIGKILL`. Behavior on system start, shutdown, suspend, resume, and hibernate including profile retention and reapplication investigated. |
| Battery charge profiles | Functional reconstruction of the profiles High Capacity, Balanced, and Eco via bits 5:4 of `0x07A6` taking ownership into account. Readback check, restoration, and coordination with fan control successfully tested. Further tests included service restarts, `SIGKILL`, power supply changes, suspend, hibernate, and system restarts. |
| Keyboard backlighting | Reconstruction of the HID protocol of the ITE controller (`048d:600b`), all twelve lighting effects, and UserMode with 116 physical key IDs. Brightness levels 0/8/22/36/50, speed, effect direction, UserMode LUT, and music line protocol investigated. Inactivity shutdown and profile management implemented and tested. No NVRAM writes. |
| CPU turbo | Independent activation and deactivation via the Linux interface `no_turbo` with subsequent readback check. No EC ownership required. |
| Hibernate | Setup of a test configuration with 48 GiB swap, Dracut resume, and the EFI variable `HibernateLocation`. Successful S4 cycles, delayed reapplication of hardware profiles, and observation of EC reset after S4. |

### 16.2 Limits of Previous Investigations

Despite extensive investigations, not all functions and relationships of the firmware could be fully deciphered. Some questions remain open, other functions were deliberately not implemented.

- **Freely selectable charge limit:** A fixed percentage charge limit could not be realized on the investigated E24. Writes to `0x07B9` and `0x07D0` were excluded for safety reasons. The NVRAM was not modified. The exact meaning of the presumed battery temperature register `0x04A2` also remains unclear.
- **Effects of charge profiles on battery health:** The firmware handles the native charge profiles. In the investigated charge cycles to 100 %, however, no measurable current or capacity limitation could be found. Statements about long-term effects on battery health (State of Health) are therefore not possible.
- **Residual current at fully charged battery:** While about 306–340 mA were still measured in the `Full` state for Balanced and Eco, the value for High Capacity was 0 mA. Which firmware algorithm is responsible for this difference remains open.
- **Temperature-dependent fan control:** The exact comparison logic (`>`, `>=`, `<`, `<=`), possible temperature filters, internal dwell times, and the selection of the temperature sensor used could not be conclusively determined. The observed switching points, for example at 66 and 59 °C with the fourth diagnostic fan curve, suggest strict comparison logic but are not sufficient as unambiguous proof.
- **GPU hysteresis:** Temperature-dependent transitions of the GPU fan channel were observed, including `raw180 → raw160 → raw180`. However, the hysteresis was not investigated with the same level of detail as the CPU channel.
- **Behavior of the second fan after restore:** After return to automatic firmware control, a temporary standstill of the second fan was observed several times. The firmware resumed operation independently. Whether this behavior is caused by internal fan logic, hysteresis, the emptied fan table, or timing could not be definitively clarified.
- **Unknown EC bits:** The meaning of bit 3 in `0x07C5` (observed value `0x28` after resume) and bit 3 in `0x0741` remains unclear. These bits are not deliberately changed by the implementation.
- **Permanent storage of RGB settings:** Storage in NVRAM was neither investigated nor implemented.
- **RGB protocol:** Individual components of the protocol could be functionally reconstructed without fully deciphering their exact meaning. These include the initialization bytes of `0x1A`, the interpretation of `0x12` as a commit command, byte 5 (`0x08`), and `0x88`.
- **Music visualization:** The audio analysis of the Windows Control Center was not reconstructed. The FFT- and RMS-based visualization used under Linux is an independent implementation.
- **Color calibration:** White calibration is based on empirical investigations on the device used. Transferability to other keyboards or controllers has not been demonstrated.
- **Hardware compatibility:** The results refer to the investigated notebook with its specific BIOS and EC version. Other models and firmware versions must be investigated separately.
- **Long-term stability:** The functions were investigated in numerous controlled tests. A continuous 48-hour full-load test and a separate long-term test with simultaneously active RGB control, user-defined fan curve, and native battery charge profile were not part of the investigations.
- **Other hardware functions:** GPU switching, MUX control, overclocking, undervolting, voltage changes, and writes to power limits are outside the project scope.

### 16.3 Open Research Questions

1. What exactly does the EC firmware do with `0x07B9` and `0x07D0`? Is there even a usable hard charge stop, or is the percentage limit on this generation only a hint for a firmware heuristic?
2. Which algorithm produces the residual current at `Full` under Balanced/Eco, and does this affect cell voltage in the long term?
3. Which exact temperature source and comparison logic does the native fan curve use for CPU and GPU, and how are filtering/dwell/hysteresis implemented?
4. Why does the second fan briefly stop after a custom restore, and under what conditions is this a deliberate firmware policy versus a restoration effect?
5. What is the meaning of the observed foreign bits on `0x07C5` and `0x0741`, and which firmware states do they represent?
6. Can the RGB white point be stabilized in a way other than via the five discrete UserMode values and the empirical E24 preset? What role does the controller play, and what role does the LED spectrum?

---

## 17. Conclusion

The starting point was a simple expectation: a charge limit for the battery under Linux. The result is significantly larger—and in one important respect smaller—than originally thought.

**Larger**, because a complete, device-validated hardware control emerged from a static analysis of the Windows Control Center:

- The inconspicuous `INOU0000` ACPI device turned out to be access to a 64-KiB EC register space.
- The native firmware proved to be an autonomous control loop for fans that is configured once and thereafter operates without periodic host writes.
- Keyboard backlighting turned out to be an independent ITE HID protocol with feature reports, interrupt OUT packets, planar music line encoding, and a discrete UserMode color LUT.
- Safe control succeeded only when ownership, split tables, readback, lease/watchdog, kernel recovery, and thermal fail-closed policies were understood as a coherent architecture—not as individual register writes.
- The comparative analysis with TUXEDO Control Center, `tuxedo-drivers`, and upstream Linux sharpened the view for similarities and differences: common Uniwill registers, but different control architecture, transport paths, and model assumptions. The TUXEDO sources served as a comparison basis, not as proof of the XMG device's behavior.
- At the end stands a native Rust/GPUI application with a narrow root helper, two custom DKMS kernel modules, a complete fan/RGB/battery/turbo/suspend/hibernate lifecycle, and an offline test basis of over 1,700 Python tests, C harnesses with ASan/UBSan, and an extensive Rust test suite.

**Smaller**, because the originally desired freely adjustable percentage charge limit cannot be demonstrably made to work on this device. The obvious path via `0x07B9` led in the controlled physical test only to a taper, not to a charge stop. The native profiles are technically controllable, but in the complete measurements up to 100 % show no measurable capacity or charge current limitation; only the residual current at `Full` distinguishes Balanced/Eco from High. This limit was not concealed by an ineffective percentage display but documented and marked as unsupported in the product.

The methodological lesson is perhaps the most important yield of this case study:

- **Static analysis produces hypotheses, not truth.** `0x046B`, `0x07D0`, the order of fan table rows, and the supposed meaning of byte 5 in the RGB effect frame were all initially plausible and all initially wrong.
- **A VM is an excellent hypothesis generator, but not a hardware substitute.** It showed what the Windows program attempts and revealed the ownership order. Whether the E24 firmware holds a value was shown only by the physical test—including the surprising reversion of `0x07A6` without ownership.
- **Firmware emulation is not the same as BIOS emulation.** What was built was a precisely emulated ACPI/EC interface with a passive register model and adapted DMI identity. This was sufficient to induce the original program to disclose its commands, but not to prove firmware policy.
- **Safety does not arise from "more caution" in general, but from concrete mechanics:** allowlists, exact fingerprints, fresh reads, single-step readback, independent watchdogs, clear error states, no blind retries, no threshold softening.
- **Failed attempts are data.** The recurring temperature-related aborts, the failed P2c table, the music zero OUT, the NVRAM-less white comparison, and the false Eco attribution made the architecture what it is today.
- **The limits of the measurements are part of the result.** Unconfirmed functions remain separated from proven functions.

In the end, the most fitting description of the project is probably that of its own beginning: one wanted only to set the charge limit—and in the end there was a case study on ACPI, Embedded Controller, firmware autonomy, HID protocols, kernel modules, thermal safety architecture, and the question of how much one really knows before writing a byte to hardware.

---

*This article describes an independent open-source research project. The actually qualified hardware is exclusively the XMG FUSION (E24) with BIOS `N.1.07A08` and EC `1.23`. No blanket compatibility or function commitments are made for other devices, firmware versions, or configurations.*
