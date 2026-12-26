# XMG Hardware Research – Vom Akkuladeproblem zur nativen Hardwaresteuerung unter Linux

> „I just wanted to set my laptop's battery charge limit on Linux. Things escalated a little.“

*Eine technische Fallstudie über Reverse Engineering, ACPI-/EC-Protokolle, virtuelle Hardware, physische Validierung und die Entstehung des Linux Control Center for XMG.*

**Hinweis zur Einordnung:** Dies ist ein unabhängiges Forschungs- und Open-Source-Projekt. Es besteht keine Verbindung zu Schenker Technologies GmbH oder der Marke XMG. Alle hier beschriebenen Hardwareaussagen wurden ausschließlich an einem konkreten Gerät validiert: einem XMG FUSION (E24), SKU `XFU15E24`, Mainboard `GM5IXxA`, BIOS `N.1.07A08` (06.11.2024), EC-Firmware `1.23`, unter Ubuntu 26.04.1 LTS mit Kernel `7.0.0-48-generic`. Aussagen zu anderen Modellen, BIOS-Versionen oder EC-Ständen sind ohne eigene Qualifikation nicht ableitbar.

---

## Kurzfassung

Am Anfang stand ein alltäglicher Wunsch: ein Ladelimit für den Akku unter Linux. Das Gerät hatte jedoch weder ein passendes Standard-Interface noch einen gebundenen Treiber, der die vorhandenen Firmware-Funktionen zugänglich machte. Aus der Suche nach dem richtigen Register wurde eine vollständige Rekonstruktion der Hardwarekommunikation:

- Das Windows-Control-Center wurde über mehrere Abstraktionsebenen hinweg untersucht: Installer, .NET-Native-Oberfläche, lokale MQTT-Kommunikation, Windows-Dienst, native DLL, Kernel-Treiber und schließlich BIOS-AML.
- Die Live-ACPI-Tabellen des Geräts wurden nur lesend erfasst und mit einem eigenen AML-Parser ausgewertet. Die tatsächlichen `ECRR`-/`ECRW`-Methoden, ihre fehlende Bereichsprüfung und die EC-Registerbelegung wurden sichtbar.
- Das originale XMG-Control-Center wurde unverändert in einer isolierten Windows-11-QEMU/KVM-VM betrieben. Ein synthetisches `INOU0000`-ACPI-Gerät, ein passiver virtueller EC und angepasste SMBIOS-Daten machten die Software beobachtbar, ohne die Herstellerbinaries zu patchen.
- Parallel dazu wurde das TUXEDO Control Center samt `tuxedo-drivers`, historischem `tuxedo-keyboard` und dem Upstream-Linux-Treiber `uniwill_laptop` als vergleichende Referenz analysiert. Das zeigte Gemeinsamkeiten im Uniwill-Registerraum, aber auch grundlegend andere Architekturen – besonders bei Lüfterkurven, Batterieprofilen und RGB.
- Tests am Notebook mussten Schritt für Schritt zeigen, welche Hypothesen auf der realen Firmware tragen. Viele Ansätze scheiterten zunächst – an mehrdeutigen Sensorwerten, falschen Registerannahmen, fehlenden Tabellenbits oder einer Firmware, die Schreibzugriffe ohne Ownership sofort zurücknahm.
- Am Ende standen eine belastbare native Lüftersteuerung mit Firmware-eigener Temperaturregelung, ein Per-Key-ITE-HID-RGB-Backend, native Ladeprofile, CPU-Turbo-Steuerung, Suspend-/Resume-/Hibernate-Integration und eigene, ausschließlich per Allowlist arbeitende Linux-Kernelmodule.
- Die ursprünglich gewünschte frei wählbare prozentuale Ladegrenze ließ sich auf diesem Gerät nicht als physisch wirksamer Ladestopp etablieren. Sie bleibt bewusst gesperrt. Die produktive Anwendung bietet stattdessen die drei nativen Firmware-Ladeprofile an – mit Anzeige des tatsächlichen Zustands und ohne Prozentregler.

Die technische Kernaussage lautet: **Protokollwissen allein reicht nicht. Erst die Verbindung aus statischer Analyse, dynamischer Trace-Beobachtung, nachgebildeter Firmware-Schnittstelle, kontrollierter virtueller Hardware, minimalen physischen Experimenten und unabhängiger Wiederherstellung ergibt eine belastbare Grundlage für Hardwaresteuerung unter Linux.**

---

## 1. Motivation und Ausgangssituation

Mein Notebook mit Intel Core i9-14900HX, NVIDIA RTX 4070, 32 logischen CPUs und 6,4-Ah-Akku lief unter Ubuntu 26.04. Für viele Nutzer ist die Erwartung an ein Linux-Gerät inzwischen selbstverständlich: Helligkeit, Lüfter, Tastaturbeleuchtung, Performance-Modi und – besonders beim dauerhaften Netzbetrieb – ein schonender Ladestand des Akkus.

Die Realität sah anders aus:

- `/sys/class/power_supply/BAT0` bot weder `charge_control_start_threshold` noch `charge_control_end_threshold`, `charge_behaviour` oder `charge_type`.
- Das Modul `uniwill_laptop` war zwar installiert, hatte aber keinen DMI-Alias für `SchenkerTechnologiesGmbH` + `GM5IXxA`. Es kannte `TUXEDO` + `GM5IXxA` sowie ältere Schenker-Boards `LAPQC71A/B`.
- Das Kernel-Modul bot ohnehin keinen Schreibpfad für Lüfterkurven; es ist im Wesentlichen ein Read-only-`hwmon`-Treiber.
- Es gab kein `platform_profile`-Gerät, keine `hwmon`-Lüfterkanäle für die beiden EC-gesteuerten Lüfter und keine Keyboard-LED-Klasse.
- Das XMG Control Center für Windows existierte, aber der Quellcode war nicht verfügbar; die zuständige .NET-Service-Komponente war zudem methodenobfuskiert.

Damit standen früh drei Fragen im Raum:

1. **Welche Hardware-Schnittstelle verwendet das Herstellerprogramm überhaupt?** Redet es direkt mit dem EC, über WMI, über ACPI-Methoden, über HID oder über mehrere Pfade gleichzeitig?
2. **Welche Adressen und Semantiken sind real, welche sind nur aus Namen oder Nachbarprodukten geraten?** Ein Registername in einer Konstantentabelle beweist nicht, dass die Firmware einen Schreibzugriff akzeptiert oder wie sie ihn interpretiert.
3. **Wie lässt sich unter Linux sicher steuern, ohne die Firmware-Schutzmechanismen zu umgehen oder ein Gerät in einen unklaren Zustand zu bringen?**

### 1.1 Vorgehensweise und Sicherheit

Bei der Untersuchung wollte ich möglichst wenig am laufenden System verändern. Gerade bei der Lüftersteuerung kann ein falsch interpretiertes Register unmittelbare Folgen haben.

Zunächst habe ich deshalb nur die Herstellerdateien und den vorhandenen Hardwarezustand untersucht. Der Installer blieb unangetastet, Windows-Treiber wurden in dieser ersten Phase nicht geladen und die Firmware wurde nicht geflasht. Die ersten Messungen beschränkten sich auf Lesezugriffe.

Für spätere Schreibversuche legte ich die zulässigen Register und Werte vorab fest. Zu jedem Versuch gehörten eine Kontrolle des Ausgangszustands, ein anschließender Readback, ein Abbruchkriterium und ein unabhängiger Wiederherstellungspfad. Die thermischen Schutzfunktionen, das Hardware-Throttling und die Notabschaltung blieben aktiv; bestehende Firmware- und Watchdog-Grenzen wurden nicht erhöht oder deaktiviert.

Auch fehlgeschlagene Versuche blieben im Archiv. Rohdaten, Kernel-Logs, Zustandsübergänge und Prüfsummen machten es möglich, ältere Annahmen später anhand der Messungen zu überprüfen. Kritische Schritte wurden zusätzlich gegengeprüft.

### 1.2 Verlauf der Forschungsarbeiten

Die Untersuchung entwickelte sich in mehreren aufeinander aufbauenden Abschnitten. Neue Erkenntnisse führten dabei regelmäßig dazu, frühere Annahmen erneut zu überprüfen und bereits entwickelte Ansätze zu überarbeiten.

| Forschungsabschnitt | Schwerpunkt | Zentrales Ergebnis |
|---|---|---|
| Bestandsaufnahme und statische Analyse | Untersuchung des Windows Control Centers, des Firmware-Pakets und der ACPI-Tabellen | Rekonstruktion der ECRR-/ECRW-Aufrufkette und Identifikation relevanter EC-Register |
| Vergleichende Treiberanalyse und virtuelle Testumgebung | Untersuchung der TUXEDO-Treiber und des Linux-Kernels, Aufbau einer instrumentierten Windows-VM mit virtuellem EC | Verständnis der Ownership-Mechanismen, Rekonstruktion der Schreibsequenzen und des Lüftertabellenformats |
| Rekonstruktion der Lüftersteuerung | Untersuchung der Tabellenstruktur, Temperaturübergänge und Firmware-Regelung | Native, autonome Lüfterregelung ohne periodische Schreibzugriffe durch den Host |
| Tastaturbeleuchtung und HID-Kommunikation | USB-Passthrough, Analyse der Windows-HID-Kommunikation und Entwicklung eines nativen Linux-Backends | Rekonstruktion des ITE-Protokolls einschließlich individueller Tastenbeleuchtung, Animationen und Musikmodus |
| Hardwarevalidierung und Wiederherstellung | Untersuchung von Neustart, Herunterfahren, Suspend, Resume und Hibernate | Wiederherstellung der Hardwarezustände und Validierung der temperaturabhängigen Lüfterregelung |
| Untersuchung der Akkuladeprofile | Vergleichende Strom-, Spannungs- und Kapazitätsmessungen unter verschiedenen Firmware-Ladeprofilen | Bestätigung der drei nativen Ladeprofile; kein Nachweis einer wirksamen frei wählbaren Ladegrenze |
| Entwicklung der nativen Anwendung | Überführung der Forschungsergebnisse in Kernelmodule, Hardwaredienste und eine Rust-/GPUI-Oberfläche | Zusammenführung der untersuchten Hardwarefunktionen im Linux Control Center for XMG |
| Systemintegration und Paketierung | DKMS, Debian-Paketierung, System-Tray, Hardwarekompatibilität, Ressourcenmessungen und Sicherheitsmechanismen | Installierbare Anwendung mit integrierter Hardwaresteuerung, Zustandsüberwachung und Wiederherstellung |

Die einzelnen Abschnitte verliefen nicht streng linear. Insbesondere die Untersuchung der Lüftersteuerung und der Akkuladeprofile erforderte wiederholte Wechsel zwischen statischer Analyse, virtuellen Experimenten und Messungen am realen Gerät.
---

## 2. Erste Untersuchungen und technische Herausforderungen

Die erste Bestandsaufnahme erfolgte ausschließlich lesend über `/sys`, `/proc`, `lsusb`, `dmidecode`, `modinfo` und Dateianalysen. Das Gerät identifizierte sich als:

| Merkmal | Wert |
|---|---|
| Hersteller / Modell | SchenkerTechnologiesGmbH / XMG FUSION (E24) |
| SKU | `XFU15E24` |
| Board | NB02 / `GM5IXxA` |
| BIOS | `N.1.07A08`, 06.11.2024 |
| EC-Firmware | `1.23` |
| CPU | Intel Core i9-14900HX, 24 Kerne / 32 Threads |
| GPU | NVIDIA RTX 4070 (diskrete GPU) |
| ACPI-Gerät | `INOU0000:00` vorhanden, kein Treiber gebunden |
| ACPI-WMI | `ABBC0F6F`, `ABBC0F72` und weitere Microsoft-ACPI-WMI-Blöcke |
| USB | ITE `048d:600b`, zwei HID-Interfaces, Vendor-Usage-Page `0xFF03` |
| Batterie | `BAT0`, 6,4 Ah Designkapazität, Li-ion, keine Threshold-Attribute |
| Kernel | `7.0.0-48-generic` |

Bei der Untersuchung ergaben sich mehrere technische Herausforderungen:

- **Analyse der ACPI-Schnittstellen.** Die ACPI-Tabellen des laufenden Systems wurden ausgelesen und hinsichtlich der herstellerspezifischen AML-Methoden untersucht. Ergänzend entstanden eigene Python-Werkzeuge zur gezielten Analyse des AML-Namensraums und der EC-Registerzugriffe.
- **Installerstruktur.** Das Windows Control Center wurde als Inno-Setup-6.3.0-Paket ausgeliefert. Die Block- und Kompressionsstruktur erforderte eine genauere Untersuchung des Installerformats und die Entwicklung eines eigenen Extraktionswerkzeugs.
- **Obfuskation der Service-Logik.** Von 8.702 Methoden der zentralen Hardware-Service-Komponente waren 5.184 durch einen einheitlichen `throw new Exception("Runtime exception")`-Stub ersetzt. Die eigentliche Programmlogik ließ sich daher nur teilweise durch statische Analyse erschließen.
- **Firmware-Paket.** Das mitgelieferte BIOS-/EC-Update erwies sich als AMI-AFU-Flasher mit einem hochentropischen `@ROM`-Container. Eine direkte Extraktion der Firmware über die üblichen UEFI-Analyseverfahren war nicht möglich.
- **Widersprüchliche Registerinformationen.** Die Konstanten des Windows Control Centers, die AML-Implementierung und die vorhandenen Linux-Treiber stimmten nicht in allen Punkten überein. Besonders bei `0x046B`, `0x07D0`, `0x07A6` und der Lüftertabelle war eine Überprüfung des tatsächlichen Firmwareverhaltens notwendig.

Die statische Analyse allein konnte diese Fragen nicht beantworten. Die offenen Punkte bildeten deshalb die Grundlage für die anschließenden Untersuchungen in der virtuellen Testumgebung und am realen Gerät.

---

## 3. Reverse Engineering des Windows Control Centers: Architektur und statische Analyse

### 3.1 Gesamtarchitektur

Die statische Analyse des Windows-Pakets ergab eine mehrstufige Architektur, die im Kern überraschend schmal ist: Die Grafikoberfläche spricht nicht direkt mit der Hardware, sondern mit einem lokalen MQTT-Broker; ein Windows-Dienst wiederum übersetzt Befehle in IOCTLs an einen Kernel-Treiber, der über die ACPI-Evaluationsschnittstelle die AML-Methoden des BIOS aufruft.

```mermaid
flowchart TD
    UWP["UWP-Oberfläche<br/>.NET Native x64"] -->|"MQTT, TCP 13688"| BRIDGE["GCUBridge.exe<br/>MQTT-Broker & Service-Host"]
    BRIDGE -->|"MQTT"| SERVICE["GCUService.exe<br/>Hardware-Service, teilweise geschützt"]
    SERVICE -->|"DLL-Exporte / DeviceIoControl"| DLL["ACPIDriverDll.dll<br/>Delphi/VCL, 4-MiB-Puffer"]
    SERVICE -->|"direkte IOCTLs"| DRV["UWACPIDriver.sys<br/>KMDF, ACPI\\INOU0000"]
    DLL --> DRV
    DRV -->|"ACPI-Methoden-Evaluation<br/>AeiC + 4CC"| AML["BIOS-AML<br/>INOU0000: ECRR / ECRW / ..."]
    AML -->|"SystemMemory 0xFE410000 + Offset"| EC["Embedded Controller"]
    SERVICE -->|"HID / SetupAPI"| ITE["ITE 8291<br/>RGB-Tastaturcontroller 048d:600b"]
    BRIDGE -->|"UEFI-Variablen"| NVRAM["UniWillVariable / NVRAM"]
```

Diese Kette war zunächst eine Rekonstruktion aus statischen Artefakten. Erst die spätere VM-Instrumentierung und die Live-AML-Analyse machten daraus eine an mehreren Stellen bestätigte Kette.

### 3.2 Installer und Nutzlast

Der rund 179 MB große Installer basierte auf Inno Setup 6.3.0. Ein erster Versuch, die enthaltenen Daten mittels LZMA zu extrahieren, scheiterte an zwei Besonderheiten des Installerformats:

1. Der Header-Blockstrom ist in 4096-Byte-Chunks mit CRC und eigenem Kompressionsflag gekapselt; die LZMA-Eigenschaften stehen nicht dort, wo ein generischer Entpacker sie erwartet.
2. Dateien mit dem Flag `CallInstructionOptimized` sind vor dem Packen einer Relativ-Offset-Transformation unterzogen worden, die vor der Hash-Prüfung rückgängig gemacht werden muss.

Nach Studium der öffentlichen Inno-Setup-Implementierung und der 6.3.0-Quellen entstand ein eigener Extraktor. Entscheidend war die Verifikation: **Alle 95 extrahierten Dateien stimmten per SHA-1 mit den Einträgen im Installer überein.** Erst diese Integritätsprüfung machte die Nutzlast als Analysegrundlage vertrauenswürdig.

Die wichtigsten Funde:

- `GCUBridge.exe`: ein nicht obfuskierter, verwalteter .NET-Dienst mit 196 Methoden, davon 157 mit echtem IL. Er bindet einen MQTT-Server auf TCP-Port 13688, verwaltet Client-IDs und Zugangsdaten, startet und überwacht `GCUService.exe` und greift über `UEFI_Firmware.dll` auf die UEFI-Variable `UniWillVariable` zu. In der Struktur `NVRAM_STRUCT` tauchen unter anderem `BatteryLimitation`, `ChargeMaximumLimit` und `ChargeMinimumLimit` auf – ihre Beziehung zu den EC-Registern blieb jedoch ungeklärt, und sie wurden nie geschrieben.
- `GamingCenter3_Cross.dll`: 28,9 MB große .NET-Native-AOT-Anwendung. Die beigepackte 158-MB-PDB enthielt private Symbolnamen für ViewModels und Seiten wie `Battery`, `Lighting`, `Performance`, `Fan_SettingsView` und `SmartLightbar`.
- `GCUService.exe`: 14,4 MB, 8.702 Methoden. 5.184 Methoden waren durch denselben Stub ersetzt, 1.861 hatten RVA 0, 1.657 andere RVAs; 941 Typnamen waren unlesbar. Ein `<Module>::.cctor` mit `VirtualProtect`/`VirtualAlloc`-Aufrufen deutete auf einen kommerziellen Schutz-/Virtualisierer hin. Die Konstanten, Methodensignaturen, P/Invokes, Zeichenketten und einige einfache Übersetzer blieben dennoch auswertbar.
- `Win32/SystrayComponent.exe`: verwalteter Tray-Helfer, der MQTT-Topics wie `Fan/Control`, `EC/Control` und `RGBKeyboard_Control` abonnierte.
- `Win32/M2Mqtt.Net.dll`: Paho-MQTT-Clientbibliothek.
- `Win32/PowerToys.KeyboardManagerEngine.exe`: unverändertes Microsoft-PowerToys-0.43.0.0-Bestandteil für Tastenbelegung, kein Hardware-Control-Pfad.

Aus den lesbaren Teilen ergaben sich bereits zentrale Bausteine:

- `Define.ECSpec` mit 257 Konstanten, darunter `ADDR_BATTERY_CHARGE_LIMIT_UP = 0x07B9` und `ADDR_BATTERY_CHARGE_LIMIT_DOWN = 0x07D0`.
- `BatteryProtection2` mit Methoden für obere/untere Ladegrenzen, Health-Modi und einem Kommando-Enum `GET`, `CHARGING_UP_LIMIT`, `CHARGING_DOWN_LIMIT`, `RECOVERY`.
- `FanBoost_Mode = 0x40` auf `0x0751`, `FanBoost_Trigger = 0x04` auf `0x0767`, Status `0x04` auf `0x0768`.
- ITE-Lichtkonstanten und lesbare Übersetzer für Helligkeit, Geschwindigkeit und Richtung, zum Beispiel Helligkeitsstufen `{0, 8, 22, 36, 50}` und Geschwindigkeitscodes `{10, 7, 5, 3, 1}`.
- P/Invokes auf `ACPIDriverDll.dll`, `hid.dll`, `setupapi.dll`, `GPUInfoDLL.dll`, `UEFI_Firmware.dll` und `powrprof.dll`.

Die Methodenobfuskation bedeutete eine harte Grenze für die statische Analyse: Die Namen und Konstanten legten das Skelett des Protokolls offen, aber die genaue Reihenfolge, Fehlerbehandlung und Zustandslogik vieler Hardwareaktionen waren nicht aus dem IL ablesbar. Genau deshalb wurde später der Weg über die dynamische Beobachtung des unveränderten Originalprogramms gewählt.

### 3.3 Die native Treiberkette

`ACPIDriverDll.dll` (Delphi/VCL, 19 Exporte) ist eine dünne Hülle um das Gerät `\\.\ACPIDriver`. Sie exportiert unter anderem `ReadEC`, `WriteEC`, `ReadCMOS`, `WriteCMOS`, `ReadMEMB`, `WriteMEMB`, `ReadPCI`, `WritePCI`, `ReadIO`, `WriteIO`, `ReadIndexIO`, `WriteIndexIO`, `SMAPCTable` und `TempRead1..3`/`TempWrite1..3`. Sie kopiert Argumente in einen globalen 4-MiB-Puffer und ruft `DeviceIoControl` auf. Für `ReadEC` lautet der IOCTL `0x9c40a488`, für `WriteEC` `0x9c40a48c`. Eine Prüfung der EC-Adresse findet in der DLL nicht statt.

Der eigentliche Treiber `UWACPIDriver.sys` (46.352 Byte, KMDF 1.15) ist an `ACPI\INOU0000` gebunden. Die INF-Datei bindet `ACPI\INOU0000`, der Gerätename ist `\DosDevices\ACPIDriver`. Der Treiber bildet aus Methodenname und Argumenten einen ACPI-Evaluationspuffer mit der Signatur `AeiC`, erwartet eine Antwort mit `AeoB`-Signatur und nutzt dafür den WMI-Pfad. Die 23 IOCTLs decken neben `ECRR`/`ECRW` auch Speicher-, PCI-, IO-, CMOS- und Vendor-Methoden ab.

Die Methodennamen liegen als 4-Byte-Tabelle im Treiber – scheinbar als `SMCR`, `SMCW`, `BRMM`, `DRCP` und so weiter. Beim Disassemblieren der Hilfsfunktion zeigte sich jedoch, dass die Bytes big-endian zu einem DWORD gepackt werden; im Speicher des laufenden AML heißt die Methode also `MMRB`, `PCRD` oder `T1RD`. Diese scheinbare Kleinigkeit war entscheidend: Ohne sie hätte man im ACPI-Namespace nach Methoden gesucht, die es nicht gibt.

### 3.4 Warum der Upstream-Linux-Treiber nicht einfach half

Der erste Vergleich mit dem Linux-Treiber `uniwill_laptop` und den TUXEDO-Quellen war ernüchternd, aber lehrreich:

- Der DMI-Eintrag für `GM5IXxA` verlangt `DMI_SYS_VENDOR="TUXEDO"`. Unser Gerät meldet `SchenkerTechnologiesGmbH`; ein normaler Bind scheitert.
- Der GM5IXxA-Deskriptor setzt `BATTERY_CHARGE_MODES` auf `0x07A6` Bits 5:4 – **nicht** `BATTERY_CHARGE_LIMIT` auf `0x07B9`.
- Der Modulparameter `force=1` aktiviert viele Features, entfernt aber ausdrücklich `BATTERY_CHARGE_LIMIT`. Ein Erzwingen wäre also nicht nur riskant, sondern für die gewünschte Funktion wirkungslos.
- Der Upstream-Treiber schreibt beim Probe, falls `0x07B9` als 0 oder >100 gelesen wird, initial `100`. Auf unserem Gerät ist der beobachtete Baseline-Wert aber `0x00`; ein solcher Probe-Write wäre eine ungefragte Firmware-Mutation gewesen.
- TUXEDO-Treiber schreiben im Probe zusätzlich Fan-, Manual-Mode- und andere Register. Solche Nebenwirkungen waren mit einem fail-closed-Ansatz unvereinbar.

Damit war klar: Man konnte die öffentlichen Treiber als **Referenz für Registerbedeutungen und Verhaltensideen** nutzen, aber nicht als fertige Lösung übernehmen. Eine ausführliche vergleichende Analyse folgt in Kapitel 9.

---

## 4. BIOS-, Firmware- und ACPI-Forschung

### 4.1 Das Firmware-Paket: ein lehrreicher Fehlschlag

Das BIOS-Update enthielt die rund 9,9 MB große Datei `GMxIX7xN107A08_CAP.efi`. Entgegen der ursprünglichen Annahme handelte es sich dabei nicht um eine gewöhnliche UEFI-Capsule, sondern um einen AMI-AFU-Flasher in Version 5.15.03. Bei der Analyse der Dateistruktur fand sich ab Offset `0x97980` ein `@UAF`-Container mit den drei Unterstrukturen `@UII`, `@CMD0` und `@ROM`.

Der `@ROM`-Block umfasste rund 9,25 MB. Die Entropie lag in 1-MiB-Fenstern bei etwa 8,00 bit/Byte – ein starkes Indiz für Kompression, Verschlüsselung oder beides. Weder die ersten 0x300 Bytes noch gängige LZMA-/zlib-Annahmen führten zu einem dekodierbaren Strom. `UEFIExtract` fand im Normalmodus keine Firmware-Volumes; im Brute-Force-Modus erschien nur der Flasher selbst als PE32-Image. Der einzige `_FVH`-Treffer lag in einem Stringbereich des Flashers, nicht in einem echten Firmware-Volume.

Konsequenzen:

- Es wurde **nichts geflasht und kein Firmware-Image extrahiert**.
- Die BIOS-/EC-Payload war über diesen Weg zunächst nicht zugänglich.
- Der entscheidende Fortschritt kam auf anderem Weg: Ich erstellte einen Dump der **laufenden** ACPI-Tabellen des Geräts.

Die Untersuchung verlagerte sich damit vom Update-Paket auf die bereits laufende Firmware.

### 4.2 Live-ACPI und der eigene AML-Parser

Die Erfassung der ACPI-Tabellen umfasste insgesamt 32 Dateien: eine rund 588 KB große DSDT, 15 SSDTs sowie Standardtabellen wie APIC, FACP, DMAR, HPET, MCFG und WSMT. Die Integrität der erfassten Dateien wurde anhand ihrer Prüfsummen überprüft.

Für die gezielte Untersuchung der herstellerspezifischen AML-Methoden entstanden ein eigener AML-Namensraum-Scanner und ein partieller Disassembler in Python. Die Ergebnisse wurden zusätzlich anhand der Rohdaten und Hexdumps überprüft.

Zentrale Befunde zu `INOU0000`:

- `_HID = "INOU0000"`, `_UID = 0`, `_STA = 0x0B`.
- `_CRS` deklariert einen `Memory32Fixed`-Bereich bei `0xFE410000`, Länge `0x1000` (4 KiB).
- Es gibt einen Mutex `UWOL`.
- `MMRW(addr, op, width, value)` erzeugt dynamisch eine SystemMemory-OperationRegion an der übergebenen Adresse und liest/schreibt Byte, Word oder DWORD.
- `ECRR(addr)` ruft `MMRW(0xFE410000 + addr, 0, 0, 0)` auf und gibt das Byte zurück.
- `ECRW(addr, value)` ruft `MMRW(0xFE410000 + addr, 1, 0, value)` auf und gibt **nichts** zurück.
- `MMRW` liefert bei ungültiger Operation/Breite den Sentinel `0xFFFFFFFE`.
- **Weder `ECRR` noch `ECRW` prüfen die Adresse gegen den 4-KiB-`_CRS`-Bereich.** `ECRW` enthält außerdem kein `Delay`/`Sleep`. Die in Linux-Treibern übliche 6-ms-Pause ist eine Konvention des Aufrufers, keine Firmware-Eigenschaft.

Der EC-Bereich selbst wird über das Gerät `EC0` gemappt: `ECMG` ist eine `SystemMemory`-Region bei `0xFE410000` mit 64 KiB Länge; `ECXP` liegt bei `0xFE410400` und deckt die Batterie-/Extended-Daten ab. In der AML sind viele Felder benannt, darunter `CGLM` bei `0x07B9` (7 Bit), `BTP0` bei `0x0704` (16 Bit), `CYCN` bei `0x04A6` (16 Bit), `CPTM`/`XHPP` bei `0x043E`, `PL1L`/`PL2L` bei `0x046A`/`0x046B`, `FPMS` bei `0x07CF` und `GFID` bei `0x07D2`.

### 4.3 Korrekturen am Bild des Windows-Treibers

Der Live-AML-Vergleich räumte mit mehreren Annahmen auf:

- Die Methoden `SMCR`/`SMCW` existieren im AML nicht. Stattdessen gibt es `RCMS`/`WCMS` für CMOS-Zugriffe.
- `T1RD` liefert eine Konstante `0x77881122`, `T2RD` und `T3RD` sind leer. Das sind keine allgemeinen EC- oder Temperaturleseroutinen.
- `T1WR` ist ein umfangreicher Vendor-Dispatch für Power-/GPU-Pfade: PL1/PL2/PL4 über `EC0.APL1/APL2/APL4`, GPU-Power-Budget-Buffer im `NPCF`-Objekt, `PWUP`/`PWBT`, Notify-Pfade. Diese Bereiche wurden als hochriskant eingestuft und nicht implementiert.
- `SMRW` ist ein In-AML-Pufferprotokoll: Es kopiert 12 Bytes in benannte AML-Puffer (abhängig von `GFID`) oder liest einen DWORD daraus. Es greift nicht auf den EC zu und ist kein EC-Registerpfad.
- `ABBC0F6F` ist im WMI-Mapping nicht generisch „GetSetULong“, sondern zeigt auf die AML-Methode `WMBC`; das WMI-Gerät `AMW0` ist Teil der OSD-/Event-Kette.
- `0x046B` ist im Live-AML eindeutig `PL2L`, nicht das zweite Byte eines zweiten Lüfter-RPM-Werts. Der Windows-Kommentar „second fan“ war für diese Firmware falsch.
- `0x07D0` hat **kein benanntes AML-Feld**. Es bleibt eine Lücke zwischen `FPMS 0x07CF` und `GFID 0x07D2`. Der Windows-Name `ADDR_BATTERY_CHARGE_LIMIT_DOWN` ist damit nur ein statischer Hinweis, keine bestätigte EC-Funktion.

### 4.4 Verifizierte EC-Registerbasis

Die folgende Tabelle fasst die für die spätere Steuerung relevanten Register zusammen. Sie unterscheidet zwischen live/am Gerät bestätigten Rollen, plausiblen Kandidaten und bewusst gesperrten Bereichen.

| Adresse | Beobachtete Rolle | Nachweis / Status |
|---|---|---|
| `0x043E` | EC-Temperatur (°C), entspricht `CPTM`/`XHPP` | AML, T3, Thermal-Benchmark; für Lüfterregel stark gestützt |
| `0x044F` | Kandidat für GPU-nahen Temperaturwert (`VGAT`) | nur lesend; Korrelation mit NVIDIA-Temperatur hoch, Einheit/Sensor nicht bewiesen |
| `0x0464/0x0465` | Hauptlüfter RPM, Big-Endian | T3/F1/F2; 2579 RPM im Idle |
| `0x046A/0x046B` | `PL1L`/`PL2L`, modusabhängig (`0x8C`, `0x4B`, `0x2D`) | Live-AML + F2; keine Lüfterdaten |
| `0x046C/0x046D` | Zweiter Lüfter RPM, Big-Endian | F2 aufgelöst; `0x046B`-Hypothese verworfen |
| `0x04A2` | Batterietemperatur-Kandidat, Rohwerte beobachtet | Semantik/Einheit unbekannt; nie als °C oder Schwelle verwendet |
| `0x04A6/0x04A7` | Ladezyklen (16 Bit) | T3: 43; später 0 bei neuem Akku |
| `0x04AB` | RSOC, grobe Kapazität in % | T3/F2; passt zu sysfs |
| `0x0704/0x0705` | `BTP0`, ACPI-Batterie-Trip-Point | AML; von Ladegrenze getrennt; Invariante 0 |
| `0x0740` | Projekt-ID | T2: `0x19` (25); nicht im statischen Enum |
| `0x0741` | Ownership/Fan-Mode; Bit 0 = Manual/Ownership, Bit 2 firmwaregesteuert, Bit 3 ungeklärt | P2a/P2b/Windows-Trace; akzeptiert inaktiv `0x00`/`0x04`, aktiv `0x01`/`0x05` |
| `0x0751` | Fan-Control; Bit 6 = Fan Boost | FB1/FB2a; Baseline `0x10`, Boost `0x50` |
| `0x0765/0x0766` | Support-Bytes, u. a. Fan-Boost-Support | FB1: `0xA1`/`0x84` |
| `0x0767` | Trigger-Byte, Bit 2 = Fan-Boost-Trigger | durch Lesezugriffe geprüft; nie geschrieben; FB2a zeigte, dass er nicht benötigt wird |
| `0x0768` | Status-Byte, Bit 2 = Fan-Boost-Status | nur lesend; spiegelt `0x0751` Bit 6 |
| `0x078E` | Feature-/Support-Byte | beobachtet `0xEC`; in TUXEDO-Quellen u. a. als Charging-Profile-Support-Bit gedeutet |
| `0x07A6` | Bits 5:4 = natives Ladeprofil (`00`/`01`/`10`); übrige Bits erhalten | P1/P2b/Phase 40; Baseline `0x01`, Eco `0x21`, Balanced `0x11` |
| `0x07B9` | `CGLM`, Bits 6:0 = prozentuales Lade-Limit, Bit 7 = Status | AML + Windows + Upstream; physisch getestet, aber kein harter Stopp beobachtet; gesperrt |
| `0x07C5` | Split-Tabellen/Modus; Bit 7 = Split, Bit 3 = nach Resume beobachtetes Fremdbit (`0x20`/`0x28`) | Windows-Trace, P2c/P2d, Phase 39F; Bit 3 erhalten, nicht gedeutet |
| `0x07C6` | Bit 2 = Custom-Fan-Tabelle aktiv | Windows-Trace, P2c/P2d; Enable zuletzt |
| `0x07D0` | Kein AML-Feld; statischer Windows-Name „charge limit down“ | immer `0x00` beobachtet; **nie schreiben** |
| `0x0F00–0x0F5F` | 96-Byte-Fan-Tabelle: 6 Blöcke à 16 Byte (CPU/GPU End-, Start-, Duty-Werte) | Windows-Trace + P2c/P2d; physisch initial `00×96` |

Aus dieser Basis entstand auch ein lokales Hardware-/Firmware-Fingerprinting: DMI-Felder, BIOS-Version, EC-Version und optional ACPI-Tabellenhashes werden gespeichert. Ändert sich der Fingerprint, gelten zuvor qualifizierte Fähigkeiten nicht mehr automatisch als gültig.

---

## 5. BIOS- und Firmware-Emulation: Was tatsächlich nachgebildet wurde – und was nicht

Die Emulation beschränkte sich auf ausgewählte Hardwareschnittstellen. Ein vollständiges XMG-BIOS wurde nicht emuliert. Die Testumgebung bestand aus vier Ebenen:

| Ebene | Tatsächliche Umsetzung | Was sie leistet – und was nicht |
|---|---|---|
| **BIOS-/Firmware-Image** | Analyse des AMI-AFU-Update-Pakets; `@UAF`/`@ROM` erkannt, aber nicht dekodiert | Keine Emulation des XMG-BIOS oder der EC-Firmware; kein Flashen |
| **Live-ACPI/AML** | Read-only-Capture der echten DSDT/SSDTs vom Gerät; eigener AML-Parser | Analyse der realen Firmware-Schnittstellen; keine Ausführung im Emulator |
| **Modifizierte ACPI-Tabellen in der VM** | QEMU/OVMF-Firmware blieb; per `-acpitable` wurde ein **zusätzliches synthetisches SSDT** geladen | Nachbildung der `INOU0000`-Hardware-Schnittstelle, nicht des restlichen BIOS |
| **Simuliertes EC-Verhalten** | Im synthetischen SSDT implementierte AML-Methoden `ECRR`/`ECRW` auf einem 4-KiB-Puffer, mit Logging | Reines passives Registermodell; keine Firmware-Policy, keine echte EC-Hardware, kein SMM |

### 5.1 Keine vollständige BIOS-Emulation

Der Versuch, das BIOS-/EC-Update-Paket statisch zu zerlegen, war ein dokumentierter Fehlschlag: Der Flasher enthielt einen hoch-entropischen `@ROM`-Block, für den weder Standard-LZMA/zlib noch `UEFIExtract` eine Firmware-Volume extrahieren konnten. Es gab daher kein XMG-BIOS-Image, das man in QEMU hätte laden oder analysieren können.

Die VM lief weiterhin auf der normalen QEMU/OVMF-Firmware. Deren ACPI-DSDT war nicht die XMG-DSDT. Es wurde auch kein vollständiger DSDT-Ersatz eingespielt, sondern lediglich ein kleines SSDT ergänzt. Die echten XMG-ACPI-Tabellen dienten als **Spezifikation und Referenz**, nicht als Emulationsgegenstand.

### 5.2 Das synthetische `INOU0000`-SSDT

Das SSDT wurde mit `iasl` aus einer kleinen ASL-Quelle kompiliert und der VM über die QEMU-Option `-acpitable` hinzugefügt. Es definierte im Wesentlichen:

```asl
// Stark vereinfachte Darstellung des Prinzips, nicht der vollständige AML-Code
Scope (\_SB) {
    Device (INOU) {
        Name (_HID, "INOU0000")
        Name (_UID, 0)
        Name (_STA, 0x0F)
        Name (_CRS, ResourceTemplate () { })   // leer wegen PnP-Konflikt in QEMU
        Name (ECB, Buffer(0x1000) { ... })      // 4096 Byte virtueller EC-RAM
        Method (ECRR, 1) { ... }                // Grenzprüfung, Logging, Rückgabe ECB[Arg0]
        Method (ECRW, 2) { ... }                // Grenzprüfung, Logging, Schreiben in ECB[Arg0]
        Method (SMRW, 1) { Return (0) }         // Stub für den SMAPCTable-Pfad
    }
}
```

Technische Details:

- **`_HID = "INOU0000"`, `_UID = 0`**: Genau diese ACPI-ID erwartete der originale `UWACPIDriver` und auch der Linux-Treiber.
- **Leeres `_CRS`**: Der erste Versuch mit dem echten `Memory32Fixed(0xFE410000, 0x1000)` führte in der QEMU/OVMF-VM zu einem Windows-PnP-Ressourcenkonflikt (`CM_PROB_NORMAL_CONFLICT`, Code 12). Mit leerem ResourceTemplate band der Treiber sauber und nutzte weiterhin den ACPI-Methodenpfad. Die fehlende Speicherressource war für die reine Methoden-Emulation unerheblich.
- **`ECB` als `Buffer(0x1000)`**: Der virtuelle EC-RAM war ein benannter AML-Puffer, kein QEMU-Gerätemodell und kein SMM-Speicher. Die unteren `0x000–0x7FF` wurden mit beobachteten physischen Baseline-Werten initialisiert; `0x800–0xFFF` enthielt `0xFF`.
- **`ECRR`/`ECRW`**: Die Methoden prüften `Arg0 < 0x1000`, lasen bzw. schrieben `ECB[Arg0]` und protokollierten jeden Aufruf über den QEMU-`isa-debugcon`-Port `0xE9` in eine Host-Datei.
- **`SMRW`**: Die SMAPCTable-Aufrufe des Dienstes landeten in einem Stub, der nullte. Das führte zu erwarteten Nullwerten im Dienstprotokoll, nicht zu einer echten Smart-APC-Tabelle.
- **Keine Firmware-Policy**: Der virtuelle EC akzeptierte jeden Schreibzugriff und behielt ihn bei. Er kannte weder Ownership-Gating noch Ladealgorithmik noch Temperaturregelung noch Hysterese.

### 5.3 Angepasste SMBIOS-/DMI-Daten

Ein weiterer notwendiger Teil der Hardware-Nachbildung war die Geräteidentität. Zunächst änderte ein libvirt-`<sysinfo type='smbios'>`-Block die von Windows gesehenen Werte nicht wie gewünscht. Erst direkte QEMU-Argumente in `<qemu:commandline>` (`-smbios type=0/1/2/3,...`) führten dazu, dass Windows meldete:

- Hersteller `SchenkerTechnologiesGmbH`, Modell `XMG FUSION (E24)`,
- SKU `XFU15E24`,
- Board `NB02` / `GM5IXxA`,
- BIOS-Hersteller `American Megatrends International LLC`, Version `N.1.07A08`, Datum `06.11.2024`.

Die Embedded-Controller-Version meldete QEMU/OVMF weiterhin als `255/255`; sie war nicht Teil der SMBIOS-Nachbildung. Projekt-ID (`0x0740=0x19`) und Feature-Probe (`0x078E=0xEC`) kamen stattdessen aus dem virtuellen EC-Registerspeicher. Die Seriennummer der Batterie in der späteren statischen ACPI-Batterie war eine erfundene VM-Kennung (`XMG-E24-VM-0001`), keine Hardwarekennung des Geräts.

### 5.4 QEMU/KVM, Windows, ACPI und virtueller EC im Zusammenspiel

Die tatsächliche Kette in der Testumgebung sah so aus:

```mermaid
flowchart TD
    HOST["Linux-Host<br/>libvirt/QEMU 10.2/KVM"] -->|"-smbios"| OVMF["OVMF/QEMU-Firmware<br/>(nicht XMG-BIOS)"]
    OVMF -->|"ACPI-Tabellen"| WIN["Windows 11 Pro im Gast"]
    HOST -->|"-acpitable xmg_ec_ssdt.aml"| ACPI["synthetisches SSDT<br/>INOU0000 + ECRR/ECRW/SMRW<br/>+ statische BAT0/AC"]
    ACPI --> WIN
    WIN -->|"originaler UWACPIDriver.sys<br/>+ GCUService.exe"| INOU["INOU0000-Methoden"]
    INOU -->|"ECB[0x000..0xFFF]"| VEC["virtueller EC-RAM<br/>(AML-Buffer)"]
    INOU -->|"debugcon 0xE9"| TRACE["Host-Trace-Datei<br/>+ JSONL-Collector"]
    WIN -->|"MQTT 127.0.0.1:13688"| TOOL["sanitized MQTT-Client<br/>+ UI-Aktionen"]
```

Wichtig:

- Die originalen Binaries `GCUService.exe` und `UWACPIDriver.sys` wurden **nicht gepatcht**; ihre Hashes entsprachen den aus dem Installer extrahierten Originalen.
- Der virtuelle EC wurde nicht über QEMU-USB, SMBus, SMM oder ein eigenes Gerätemodell bereitgestellt, sondern vollständig in AML-Methoden innerhalb des Gastes simuliert.
- Der Host-Trace-Pfad war rein lesend für die Analyse; es gab keine Weiterleitung virtueller EC-Zugriffe an den physischen EC des Notebooks.
- Die Gast-VM war eine bestehende, speziell für diese Analyse verwendete Windows-11-Installation (Build 26200, deutsche Oberfläche). Die darin installierte Control-Center-Version war 5.9.50.35 mit `GCUService.exe` 1.0.2.70 und `UWACPIDriver` 10.48.11.331.
- Für die Aufzeichnung waren zusätzlich ein lokaler QEMU-Debugcon-Kanal, ein temporärer Host-HTTP-Jobkanal im libvirt-Netz und ein SYSTEM-Scheduled-Task-Agent im Gast im Einsatz. Diese Host-Änderungen waren eng begrenzt und dokumentiert; QEMU benötigte lokale AppArmor-Freigaben für die SSDT- und Trace-Datei.

### 5.5 Welche Erkenntnisse die kontrollierte Umgebung lieferte

Die nachgebildete Firmware-Schnittstelle war kein Selbstzweck; sie ermöglichte erst die tiefe Untersuchung des unveränderten Originalprogramms:

- Der originale Dienst band `ACPI\INOU0000\0` als `ACPIDriver` mit Status OK und meldete statt `ACPIDriver Init Fail !` nun **`ACPIDriver Init Ready !`**.
- Alle EC-Zugriffe des Dienstes erschienen als `ECRR`-/`ECRW`-Aufrufe mit exakter Adresse, Reihenfolge und Wert im Trace – ohne Dekompilierung der geschützten .NET-Methoden.
- Sichtbar wurde die Startup-Reihenfolge: erst `0x0709`/`0x0708`, dann `0x0741` per `current | 0x01` (Ownership), dann Profil `0x07A6`, dann RGB-/Fan-Initialisierung, schließlich Tabellenwrites und `0x07C6=0x04`.
- Der komplette geordnete Shutdown-Pfad des Dienstes wurde sichtbar: `0x07C6` aus, Profilbits zurück, Fan-/Performance-Register, und **zuletzt** `0x0741` Bit 0 löschen.
- Die MQTT-Aktionspfade für Batterieprofil und Fan Boost wurden reproduzierbar: Eine injizierte `HEALTHYMODE`-Nachricht löste exakt denselben `0x07A6`-Write aus wie ein UI-Klick.
- Der Fan-Tabellen-Init, der MQTT-Kurven-SET mit 47-Byte-Block und die Performance-Profilwechsel wurden erstmals als vollständige Registerfolgen beobachtbar.
- Die Abwesenheit von `0x07B9`/`0x07D0`-Zugriffen über die gesamte Trace-Dauer war selbst ein starkes Ergebnis: Das Originalprogramm nutzte den prozentualen Ladegrenzpfad in dieser E24-Instanz nicht.

### 5.6 Grenzen der Emulation und Übertragung auf physische Hardware

Die Emulation hatte klare und dokumentierte Grenzen:

1. **Keine reale EC-Firmware**: Das Modell implementierte keine Ownership-Prüfung, keine Ladekurve, keine Temperaturregelung und keine Hysterese. Ein Schreiben auf `0x07A6` „blieb“ in der VM immer stehen. Genau diese Lücke wurde beim ersten physischen P1-Versuch sichtbar: Auf dem realen E24 wurde das Profil ohne Ownership innerhalb von Sekundenbruchteilen zurückgenommen.
2. **Keine echte ACPI-WMI-Umgebung**: Das synthetische SSDT bildete `INOU0000` und die EC-Methoden nach, aber nicht das komplette WMI-/OSD-Ökosystem des echten BIOS (AMW0, Events, `_Q53` usw.). Der physische Fan-Boost-Knopf und seine WMI-Notification `0xD2` wurden separat auf realer Hardware beobachtet.
3. **Mock-Werte sind keine Firmware-Defaults**: Der Fan-Tabellenbereich war im virtuellen EC mit `0xFF` initialisiert. Die im Trace sichtbaren Tabellenbytes `0xFF`/`0xFE`/`0x00` waren Software-Writes auf einem Mock, keine gültigen E24-Kurven. Die physische Erfassung ohne Schreibzugriff ergab später `00×96`.
4. **Keine GPU-/Hardware-Policy**: Die VM hatte keine diskrete NVIDIA-GPU und keine echten Sensoren; GPU-Kurven, Hysterese und reale Lüfterantwort waren nicht abbildbar.
5. **Kein Suspend/Resume**: QEMU/OVMF meldete S3/S4 als nicht unterstützt; ein Host-Pause/Resume war kein ACPI-S3. Reale Suspend-/Hibernate-Pfade mussten physisch untersucht werden.
6. **Kein dynamisches Batterie-Hotplug**: Eine dynamische Batterie-ACPI-Variante, die aus dem `ECB`-Puffer las, erwies sich in Windows als instabil (hängende Batterieabfrage, wiederholte Dienstinitialisierung) und wurde nach dem fehlgeschlagenen Versuch verworfen. Stattdessen kamen statische AC-online-/AC-offline-Varianten zum Einsatz.

Konsequenz: Die VM lieferte **Software-Verhalten auf Mock-Hardware**, nicht **Firmware-Verhalten auf realer Hardware**. Jede Hypothese aus der VM musste durch eine physische Beobachtung bestätigt, eingeschränkt oder verworfen werden. Die spätere Validierungskette in Kapitel 10 macht diese Trennung explizit.

---

## 6. Instrumentierung der Windows-Testumgebung und dynamische Traces

### 6.1 Die Testumgebung

Als Testumgebung diente eine Windows-11-Pro-VM (Build 26200) unter QEMU 10.2.1 und libvirt 12.0.0. Die virtuelle Maschine basierte auf dem Q35-Maschinentyp (`pc-q35-10.2`) und verfügte über 12 vCPUs, 18 GiB RAM sowie eine isolierte Netzwerkverbindung.

Um das Verhalten des Windows Control Centers systematisch untersuchen und einzelne Versuche reproduzieren zu können, wurde die virtuelle Maschine um mehrere Schnittstellen zur Steuerung und Datenerfassung erweitert:


- **Kommunikation zwischen Host und Gast:** Ein eigener HTTP-basierter Kommunikationskanal ermöglichte die Übertragung von PowerShell-Skripten und die Rückführung der Untersuchungsergebnisse. Der Netzwerkzugriff war auf das virtuelle Subnetz und den benötigten Port beschränkt.
- **Automatisierung innerhalb der VM:** Ein als SYSTEM ausgeführter PowerShell-Dienst auf Basis einer geplanten Windows-Aufgabe ermöglichte wiederholbare Untersuchungen mit administrativen Rechten, auch über Neustarts des Gastsystems hinweg.
- **Datenerfassung:** Die Untersuchung kombinierte EC-Traces über QEMU-Debugcon, einen eigenen MQTT-Client, Registry- und Ereignisprotokolle sowie PnP- und DMI-Abfragen. Für die spätere Untersuchung der Tastaturbeleuchtung kamen USB-Mitschnitte hinzu.
- **Erweiterung der virtuellen Hardware:** Über `-acpitable` wurde das synthetische SSDT eingebunden. Die Trace-Ausgabe erfolgte mittels `-chardev file` und `-device isa-debugcon`. Ergänzend wurden die SMBIOS-Daten angepasst und die AppArmor-Konfiguration für den Zugriff auf die benötigten Dateien erweitert.

Während der Untersuchung der ACPI- und EC-Kommunikation bestand keine direkte Verbindung zur entsprechenden physischen Hardware des Notebooks. Erst für die spätere Analyse des RGB-Protokolls wurde gezielt USB-Passthrough eingesetzt.

Die virtuelle Maschine diente damit nicht lediglich als Ausführungsumgebung für das Windows Control Center, sondern als instrumentierter Prüfstand. Durch die nachgebildeten ACPI-Schnittstellen und den virtuellen EC konnten Hardwarezugriffe beobachtet, protokolliert und unter kontrollierten Bedingungen wiederholt werden.

### 6.2 Trace-Kanäle und Grenzen der Beobachtbarkeit

Die dynamische Analyse kombinierte mehrere Beobachtungsebenen, um die Kommunikation zwischen Benutzeroberfläche, Windows-Dienst, Kernel-Treiber und virtueller Hardware nachzuvollziehen.

| Kanal | Beobachtete Informationen | Grenzen der Untersuchung |
|---|---|---|
| ACPI-Methodengrenze (`INOU.ECRR`/`ECRW`) | Exakte Registeradresse, alter und neuer Wert, Reihenfolge, Sequenznummer und zeitliche Zuordnung über den Host-Collector | Keine Zuordnung zu einzelnen Threads oder Prozessen, keine Roh-IOCTL-Puffer |
| MQTT auf `127.0.0.1:13688` | Topics und Payloads der Kommunikation zwischen Benutzeroberfläche und Dienst sowie gezielt gesendete MQTT-Nachrichten | Keine unmittelbare Einsicht in die interne Verarbeitung der Nachrichten |
| Registry und Ereignisprotokolle | `HealthProtectionStatus`, `BIOS_PROJECT_ID`, `TypeCSupport`, Dienstinitialisierung, `ACPIDriver Init Ready/Fail` und Fehlerereignisse | Keine NVRAM-Inhalte |
| Dokumentation der Benutzeroberfläche | Screenshots der Profilauswahl, Dialoge, Akkuzustände und sichtbaren Funktionszustände | Keine Aussage über die interne Hardwarekommunikation ohne Abgleich mit den aufgezeichneten Traces |
| UEFI-Variablen | Untersuchung des möglichen Lesezugriffs | Keine vollständige Auswertung der Variableninhalte, keine Schreibzugriffe oder NVRAM-Änderungen |
| Statische Binäranalyse | PDB-Symbole, Metadaten, Konstanten, MQTT-Templates und P/Invokes | Keine Laufzeitdekryptierung der geschützten IL-Methoden |

Die ACPI-Methodengrenze erwies sich als wichtigste Beobachtungsebene für die Rekonstruktion der EC-Kommunikation. Sie machte sichtbar, auf welche EC-Adressen der originale `GCUService` über den originalen `UWACPIDriver` tatsächlich zugriff, unabhängig davon, ob die zugehörige Programmlogik statisch analysierbar oder durch Obfuskation geschützt war.

Die interne IOCTL-Zuordnung wurde ergänzend aus der statischen Treiberanalyse rekonstruiert und mit den aufgezeichneten ACPI-Methodenaufrufen abgeglichen.

Eine weitere zentrale Beobachtungsebene war die MQTT-Kommunikation. Da `GCUBridge` einen lokalen Broker auf `127.0.0.1:13688` betrieb, ließ sich der Nachrichtenaustausch zwischen Benutzeroberfläche und Dienst mit einem eigenen MQTT-Client untersuchen. Die dafür benötigten Zugangsdaten wurden ausschließlich zur Laufzeit verwendet und weder in Skripten noch in Protokollen oder der Dokumentation gespeichert.

Durch das gezielte Senden einzelner MQTT-Nachrichten konnte anschließend überprüft werden, welche Hardwarezugriffe diese auslösten. So führte eine `HEALTHYMODE`-Nachricht zum selben Schreibzugriff auf das EC-Register `0x07A6` wie die entsprechende Profilauswahl in der Benutzeroberfläche.

Damit ließ sich der Zusammenhang zwischen Benutzeraktion, MQTT-Nachricht und EC-Registerzugriff experimentell nachvollziehen.

### 6.3 Beobachtete Lebenszyklen und Befehlsfolgen

Die Trace-Daten zeigten ein konsistentes Muster über mehrere Start- und Testphasen:

- **Start:** Zuert wurden `0x0709` und `0x0708` gesetzt, dann folgte das Ownership-RMW auf `0x0741` (`current | 0x01`), dann die Profilanwendung über `0x07A6`, dann RGB-/Fan-Initialisierung, Tabellenwrites und `0x07C6=0x04`. Die genaue Reihenfolge und Zeitabstände wurden in einer sauberen Startsequenz dokumentiert.
- **Profilwechsel:** Ein UI-Klick oder MQTT-Befehl führte zu einem RMW auf `0x07A6` (`(old & ~0x30) | Profilbits`). Die Registry wurde passend aktualisiert; `0x0741` wurde nicht erneut geschrieben.
- **Performance-Modi und Fan:**

  - Enthusiast/Performance: `0x0743=0x04`, `0x0744=0x5F`, `0x0751` von `0xA0` auf `0x00`; Tabellen neu geschrieben; `0x07C6=0x04`.
  - Balanced: `0x0743=0x04`, `0x0744=0x5F`, `0x0751` auf `0xA0`; Tabellen neu geschrieben; `0x07C6=0x04`.
  - Manuelles Profil: `0x0727=0x40`, `0x0751=0x00`, `0x0726=0x80`, Tabellen; `0x07C6` getoggelt.
  - Fan Boost: `0x0751` Bit 6 (`0xA0→0xE0` im Mock), `0x0727`/`0x0726` unverändert; **kein** `0x0767`-Trigger-Write in den UI-Toggles.
  - Manuelle Lüftersteuerung: `0x07C5` Bit 7 (`0x20↔0xA0`); Fan-Dynamics über `0x0787` (`0x00→0x83`, Slider `0xE4`, aus `0x00`).
- **MQTT-Kurven-SET:** Der UI-Metadaten-Template und ein verifizierter MQTT-Roundtrip zeigten, dass `SET_FAN_SPEED_CURVE_SETTING` mit `Type:"CPU"` oder `"GPU"` und `T0..T15` genau die Duty-Bytes des gewählten 47-Byte-Blocks mit `2 × Prozent` schreibt; die Temperaturbytes werden unverändert mitgeschrieben. Der Custom-Modus bleibt dabei aktiv.
- **Geordneter Dienst-Stopp:** `0x07C6 0x04→0x00`, `0x07A6` Profilbits zurück, `0x0751`, `0x0727`, `0x0726`, `0x0786/0x0787`, dann `0x0741 0x01→0x00` **als letzter Write**.
- **Harter Prozess-Kill:** Kein Cleanup; beim Neustart des Dienstes wurde `0x0741=0x01` vorgefunden und mit `0x01→0x01` bestätigt. Ein Kill von `GCUBridge` führte dagegen noch zur Cleanup-Sequenz des Kindprozesses.
- **UI-Schließen:** Keine EC-Zugriffe; Broker und Dienst liefen weiter.
- **Windows-Shutdown/Neustart:** Der Dienst stürzte mit einer unbehandelten .NET-Exception ab; es gab keine geordnete `0x0741`-Freigabe. Beim nächsten Boot initialisierte der virtuelle EC `0x0741=0x00`, der Dienst setzte es dann wieder auf `0x01`. Ob echte Hardware den Besitzerzustand über einen OS-Shutdown hinweg behält, blieb damit eine offene physische Frage.
- **Suspend/Resume:** War im Gast nicht verfügbar (Firmware meldete S3/S4 als nicht unterstützt); QEMU-Pause war kein ACPI-S3 und erzeugte keine Gast-EC-Aktivität.

### 6.4 Synthetische Batterie- und Netzteil-Simulation

Um batterieabhängige UI-Pfade zu beobachten, wurde das SSDT um `AC` (`ACPI0003`) und `BAT0` (`PNP0C0A`) erweitert:

- **Statische AC-online/charging-Variante:** `_PSR=1`, `_BST={state=2, rate=2074 mA, remaining=4800 mAh, voltage=16114 mV}`, `_BIF` mit 6400 mAh Design-/Last-Full-Kapazität, 15.480 mV Designspannung, Li-Ion. Windows meldete 75 % und „Charging“.
- **Statische AC-offline/discharging-Variante:** `_PSR=0`, `_BST={1, 850 mA, 4800 mAh, 16114 mV}`; Windows meldete 75 %, „Discharging“ und ca. 5 h 38 min Restzeit.
- Die Werte basierten auf zuvor gemessenen E24-Größen (6,4 Ah Design, 4,8 Ah bei 75 %, ~16,1 V, 2,074 A laden), waren aber statische Testdaten und keine echten Batteriemessungen.
- Mit sichtbarer Batterie erschien zusätzlich die Seite „Akku-Status“ mit Kapazität und Restzeit; die Seite „Lade-Profil“ blieb die einzige ladeprofilbezogene Steuerung. Es erschien **kein** Prozentregler, und `0x07B9`/`0x07D0` blieben in allen gültigen Läufen unberührt (0 von 29.972 EC-Zugriffen).
- Die erste dynamische Variante, bei der `_BST`/`_PSR` Bytes aus `\_SB.INOU.ECB` lasen, führte zu einer unzuverlässigen Batterieanzeige, einer hängenden WMI-Abfrage und einer wiederholten Dienst-/Tabelleninitialisierungsschleife. Dieser Lauf wurde als fehlgeschlagener Versuch archiviert und nicht zur Verhaltensableitung verwendet.

### 6.5 Die Mock-Grenze als methodische Disziplin

Die Trace-Dokumente kennzeichnen konsequent, welche Aussage direkt am Originalprogramm beobachtet wurde (z. B. `[O]`), welche aus der Mock-Umgebung stammt (`[M]`), welche nur eine Inferenz ist (`[I]`) und welche physisch verifiziert wurde (`[P]`).

Das war keine Pedanterie, sondern notwendige Erkenntnistheorie: Der virtuelle EC konnte zeigen, dass `GCUService` beim Start `0x0741 |= 0x01` schreibt und danach `0x07A6` ändert. Er konnte aber nicht zeigen, ob die reale E24-Firmware diese Reihenfolge verlangt, den Profilwert ohne Ownership verwirft, welchen Einfluss die Fan-Tabelle auf reale Lüfter hat oder ob `0x07B9` tatsächlich einen Ladestopp bewirkt. Diese Fragen wurden erst durch die späteren physischen Experimente beantwortet.

---

## 7. Rekonstruktion der Hardwarekommunikation

### 7.1 Zwei getrennte Transportwege

Die Hardwarekommunikation auf dem E24 läuft über zwei völlig unterschiedliche Transporte:

1. **EC-Register über ACPI:** `ECRR(addr)`/`ECRW(addr, value)` als Byte-Transaktionen über `INOU0000` und das 64-KiB-EC-Fenster bei `0xFE410000`. Dieser Weg wird für Lüfter, Ownership, Batterieprofil, Ladegrenze, Power-Limits und Telemetrie genutzt.
2. **ITE-HID für die Tastatur-RGB:** Der Controller `048d:600b` läuft über 8-Byte-Feature-Reports und 64-Byte-Interrupt-OUT-Pakete. Er hat mit dem EC-Registerraum nichts zu tun; die EC-RGB-Adressen `0x0769`–`0x076B` aus älteren Uniwill-Karten sind hier nicht der aktive Pfad.

Zusätzlich existiert eine dünne WMI-/OSD-Schicht: Der physische Fan-Boost-Knopf löste ein WMI-ACPI-Event vom Typ `0xD2` aus; die eigentliche Statusänderung fand aber im EC statt (`0x0768` Bit 2, `0x0751` Bit 6). Das WMI-Event war die Benachrichtigung an das OS, nicht der Befehl selbst.

### 7.2 Die ECRR/ECRW-Regeln

Aus AML, Windows-Treiber und Upstream-Quellen ergibt sich ein präzises Bild:

- `ECRR` liest genau ein Byte an `0xFE410000 + addr`; `ECRW` schreibt genau ein Byte und liefert kein Ergebnis.
- Die AML greift auf eine dynamische `SystemMemory`-Region zu und schützt sich nur mit dem Mutex `UWOL`.
- Es gibt in der AML **keine** Prüfung, ob `addr` innerhalb des deklarierten 4-KiB-Bereichs oder überhaupt im EC-Fenster liegt.
- Die 6-ms-Wartezeit zwischen Zugriffen ist Aufrufer-Konvention. Sie ist wichtig, weil der EC sequenziell gelesen wird und nicht-atomare Snapshot-Lesungen sonst inkonsistent werden können.

Genau deshalb wurden alle produktiven Zugriffe in Kernelmodule verlagert: Die Module kennen nur feste, fest zugelassene Adressen und Werte, prüfen DMI/BIOS/EC-Fingerprint und `INOU0000`, halten den Zugriff serialisiert und führen keine beliebigen Nutzereingaben aus.

### 7.3 Ownership als Zustandsmaschine

`0x0741` ist kein einfaches „an/aus“-Bit, sondern ein Zustandsfeld mit firmwaregesteuerten Anteilen:

| Zustand | Beobachtete Werte | Bedeutung |
|---|---|---|
| Inaktiv | `0x00`, `0x04` | Bit 0 = 0; Bit 2 kann 0 oder 1 sein |
| Aktiv | `0x01`, `0x05` | Bit 0 = 1; Bit 2 kann 0 oder 1 sein |
| Unerwartet | alle anderen 252 Werte | fail-closed, keine blinde Wiederherstellung |

Die Firmware kann Bit 2 während einer aktiven Sitzung selbst ändern (`0x05 → 0x01`). Deshalb ist es falsch, einen historischen Bytewert `0x04` erzwingen zu wollen. Die sichere Regel lautet:

- Nur Bit 0 setzen/löschen, übrige Bits aus einem frischen Read übernehmen.
- Akzeptierte Zustände statt exakter Historienwerte prüfen.
- Änderungen von Bit 2 protokollieren, aber nicht „zurückkorrigieren“.
- Bei einem unerwarteten Wert **nicht** schreiben, sondern in einen expliziten Review-/Fault-Zustand gehen.

Da Read-Modify-Write auf EC-Ebene nicht atomar ist, gibt es zwischen `ECRR` und `ECRW` ein theoretisches Rennen mit der Firmware. Die Implementierung reduziert das Risiko durch frische Reads, genau einen Schreibzugriff pro Übergang, Akzeptanzklassen und einen unabhängigen Watchdog.

Diese Erkenntnis veränderte den weiteren Entwurf der Hardwaresteuerung grundlegend. Statt zuvor gelesene Registerwerte unverändert wiederherzustellen, musste die Implementierung zwischen selbst kontrollierten Bits und firmwaregesteuerten Zuständen unterscheiden.

Ziel war nicht mehr die Wiederherstellung eines historischen Registerabbilds, sondern die Rückkehr in einen gültigen Betriebszustand unter Berücksichtigung der zwischenzeitlichen Firmwareänderungen.

Dieses Prinzip wurde zu einem zentralen Bestandteil der späteren Kernelmodule und ihrer Wiederherstellungslogik.



### 7.4 Fan-Tabelle und native Temperaturregelung

Die physische Fan-Tabelle belegt `0x0F00–0x0F5F` als 96 Byte in sechs 16-Byte-Blöcken:

| Block | Adresse | Rolle |
|---|---|---|
| CPU `UpT` | `0x0F00–0x0F0F` | Temperaturgrenzen für Aufwärtswechsel |
| CPU `DownT` | `0x0F10–0x0F1F` | Temperaturgrenzen für Abwärtswechsel |
| CPU `Duty` | `0x0F20–0x0F2F` | PWM-Rohwerte 0–200 = `2 × Prozent` |
| GPU `UpT` | `0x0F30–0x0F3F` | analog für den zweiten Kanal |
| GPU `DownT` | `0x0F40–0x0F4F` | analog |
| GPU `Duty` | `0x0F50–0x0F5F` | analog |

Die Erfassung ohne Schreibzugriff am 19.12. ergab: **alle 96 Bytes waren `0x00`**, während die automatische Firmwarekühlung normal arbeitete (`0x07C6 = 0x00`, `0x07C5 = 0x20`). Der Zero-Bereich ist also kein gültiger aktiver Kurvensatz, sondern ein deaktivierter/leerer Custom-Bereich. Die automatische Firmwareregel nutzt intern andere Daten oder einen nicht sichtbaren Zustand.

Der zentrale Befund über die XMG-Architektur war später: Bei einer gültigen Tabelle schreibt der Host die Konfiguration **einmal**, und die EC-Firmware übernimmt danach die Temperaturauswertung und die PWM-Rampe autonom. Während beobachteter autonomer Temperaturübergänge fanden **null Host-EC-Schreibzugriffe** statt. Das unterscheidet XMG von einem TUXEDO-artigen Modell, bei dem ein Userspace-Dienst im Sekundentakt Sollwerte berechnet und schreibt.

Die genaue Tabellen-zu-EC-Abbildung ist nicht intuitiv – sie wurde erst aus Windows-Traces mit unterschiedlichen Testwerten und später am Gerät bestätigt:

- `EC UpT[0..14] = Vendor-UpT[1..15]`, `EC UpT[15] = 255`
- `EC DownT[0] = 0`, `EC DownT[1..15] = Vendor-DownT[0..14]`
- `EC Duty[k] = 2 × Vendor-Duty[k]`

Wer naiv die Vendor-Zeilen 0..15 in die EC-Blöcke kopiert, verschiebt alle Temperaturgrenzen um eine Zeile. Genau das war Ursache mehrerer zunächst unverständlicher Beobachtungen.

### 7.5 Batterieprofil und Ladegrenze

Die Quellenlage zur Batterie war von Anfang an gespalten:

- **AML:** `CGLM` bei `0x07B9` ist ein 7-Bit-Feld. `BAT0._BST` setzt das ACPI-Statusbit 3 („not charging“), wenn `CGLM` zwischen 1 und 99 liegt. `0x07D0` hat kein AML-Feld.
- **Windows:** `ADDR_BATTERY_CHARGE_LIMIT_UP = 0x07B9`, `ADDR_BATTERY_CHARGE_LIMIT_DOWN = 0x07D0`; `BatteryProtection2`-Methoden und Kommandos sind vorhanden, die Methodenkörper aber geschützt.
- **Upstream Linux:** `0x07B9` Bits 6:0 als `charge_control_end_threshold`, Bit 7 als volatiler Status `CHARGE_CTRL_REACHED`; Schreibzugriffe löschen nie Bit 7, sondern maskieren `0x7F`. Der GM5IXxA-Eintrag nutzt allerdings `BATTERY_CHARGE_MODES` (`0x07A6[5:4]`) und kein `0x07B9`-Limit.
- **Windows-VM:** Kein einziger Zugriff auf `0x07B9` oder `0x07D0`; nur `0x07A6`-Profilwechsel.

Damit gab es drei konkurrierende Hypothesen: ein prozentuales Limit über `0x07B9`, ein zweiter Schwellwert über `0x07D0` und native Profile über `0x07A6`. Die Wahrheit musste physisch geklärt werden – und die Auflösung fiel anders aus als erhofft.

---

## 8. Rekonstruierte Befehlsketten: vom Klick bis zur Hardwareoperation

Die folgende Darstellung rekonstruiert vollständige Ketten über alle Abstraktionsebenen. Jede Kette unterscheidet, was im Windows-Mock beobachtet, was statisch belegt und was später am Gerät bestätigt wurde.

### 8.1 Batterieprofil: UI-Klick bis EC-RMW

**Beobachtete Kette (Windows-VM, Originalsoftware unverändert):**

1. **UI:** Der Benutzer wählt im Control Center unter „Akku → Lade-Profil“ eine der drei Optionen: Maximale Kapazität (High), Ausgeglichen (Balanced) oder Sparsam (Eco/Stationary).
2. **MQTT:** Die UI veröffentlicht auf `BatteryProtection/Control` eine JSON-Aktion:
   - `{"Action":"PERFORMANCEDMODE"}` für High,
   - `{"Action":"BALANCEDMODE"}` für Balanced,
   - `{"Action":"HEALTHYMODE"}` für Eco.
   Ein periodischer Statusabruf nutzt `{"Report":"GET"}`; der Dienst antwortet auf `System/BatteryProtection` mit Status-JSON.
3. **GCUService:** Der Dienst (der `0x0741` Bit 0 bereits beim Start gesetzt hat) liest `0x07A6` per `ECRR` und schreibt dann per `ECRW` `(old & ~0x30) | profilbits`:
   - High: `0x00` in Bits 5:4,
   - Balanced: `0x10`,
   - Eco: `0x20`.
   Non-Profile-Bits bleiben erhalten. Im Trace erschienen zum Beispiel `0x19→0x09` (High), `0x09→0x19` (Balanced), `0x19→0x29` (Eco); das Bit 3 (`0x08`) war zuvor beim Öffnen eines UI-Kontexts gesetzt worden und wurde von den Profilwechseln nicht verändert.
4. **Registry:** Parallel wird `HKLM\SOFTWARE\OEM\GamingCenter2\BatteryProtection2\HealthProtectionStatus` auf `0`/`1`/`2` gesetzt. Beim nächsten Dienststart wird dieser Wert gelesen und das Profil erneut angewendet.
5. **EC:** Der virtuelle EC speichert den Wert. Auf realer Hardware wird das Profil nur unter aktiver Ownership gehalten; ohne sie wechselt zurück der EC innerhalb von etwa 2 s auf High.

**Nicht vorkommende Schritte:** Kein `0x07B9`, kein `0x07D0`, kein `0x0741`-Write während der Profiländerung, kein sofortiger Readback nach dem `ECRW`. Die sechs begrenzten MQTT-Kandidaten für `CHARGING_UP_LIMIT` erzeugten keinen EC-Zugriff; die geschützten Methodenkörper gaben den Trigger nicht preis.

**Physische Ergänzung:** Auf dem realen E24 wurde die Kette ab `0x0741` und `0x07A6` in P2a/P2b/Phase 40 reproduziert. Das Profil blieb unter Ownership stabil, wurde nach Freigabe zurückgesetzt und zeigte in den vollständigen Ladekurven keine messbare Kapazitätsbegrenzung.

### 8.2 Startup, Ownership und geordneter Dienst-Stopp

**Startkette (Mock-Beobachtung, sauberer AC-Boot):**

1. Dienstinitialisierung schreibt `0x0709=0x05`, `0x0708=0x01`.
2. `ECRR 0x0741` liefert `0x00` oder `0x04`; `ECRW 0x0741` schreibt `current | 0x01` (`0x04→0x05` bzw. `0x00→0x01`).
3. Profilanwendung über `0x07A6` (RMW Bits 5:4).
4. RGB-/Trigger-/Fan-Konfiguration: u. a. `0x078C`, `0x0767`, `0x0751`, `0x0727`, `0x0726`.
5. Fan-Tabellen-Initialisierung: `0x07C6 0x04→0x00`, 94 Tabellenwrites, `0x07C6 0x00→0x04`.
6. Spätere periodische Polls bestätigen `0x0741`/`0x07A6` unverändert.

**Stoppkette (graceful service stop, 9 ECRW in diesem Beispiel):**

1. `0x07C6 0x04→0x00` (Custom-Fan aus)
2. `0x07A6` Profilbits zurück auf High (z. B. `0x29→0x09`), Non-Profile-Bits erhalten
3. `0x0751` zurück auf `0xA0`
4. `0x0727 0x40→0x00`, `0x0726 0x80→0x00`
5. `0x0786/0x0787→0x00`
6. `0x07A6` erneut (no-op)
7. **Zuletzt:** `ECRR 0x0741` → `ECRW 0x0741` `current & ~0x01` (`0x01→0x00`)

Diese Reihenfolge – zuerst abhängige Subsysteme zurücknehmen, Ownership zuletzt freigeben – wurde zum Vorbild für die eigene Restore-Architektur.

### 8.3 Fan Boost: UI/MQTT bis zur Hardware

**Windows-VM (Mock-Beobachtung):**

1. UI sendet auf `Fan/Control` `{"Action":"FAN_BOOST_ON"}` bzw. `FAN_BOOST_OFF`.
2. `GCUService` liest `0x0751`, schreibt das RMW-Ergebnis `0xA0→0xE0` (Baseline des Mocks) bzw. `0xE0→0xA0`.
3. `0x0727`/`0x0726` werden gelesen und unverändert zurückgeschrieben.
4. **Kein `0x0767`-Trigger-Write** wurde in diesen UI-Toggles beobachtet; der Dienst schrieb direkt `0x0751` Bit 6.
5. `0x0768` blieb im Mock ein Statusbyte; auf realer Hardware bestätigte der FB1-Test, dass die Firmware es auf `0x04` setzt, sobald Boost aktiv ist.

**Physische Kette:**

- Physischer Knopf: EC setzt `0x0751` Bit 6, `0x0768` Bit 2; WMI-Event `0xD2` benachrichtigt das OS. Kein Software-Trigger nötig.
- Software-FB2a: Ein einziges `ECRW(0x0751, 0x50)` (bei Baseline `0x10`) genügt; nach ca. 200 ms erscheint Status `0x04`; Fan-PWM steigt auf 200/200 und ~5.600 RPM. Zum Beenden ein `ECRW(0x0751, 0x10)`.
- In der produktiven nativen Kurvenarchitektur bleibt die Tabelle unverändert; der Boost ist ein Overlay über `0x0751` Bit 6 und kostet genau zwei Writes pro Zyklus.

### 8.4 Fan-Kurve: MQTT-SET, Tabelleninitialisierung und deren Grenzen

**MQTT-Kurven-SET (Mock + Originaldienst verifiziert):**

1. UI-Metadaten enthalten das Template `{"Action":"SET_FAN_SPEED_CURVE_SETTING","Name":"M4T1","Type":"CPU"|"GPU","T0":...,"T15":...}` sowie `GET_FAN_SPEED_CURVE_SETTING` und `RESTORE_FAN_SPEED_CURVE_SETTING`.
2. Der Dienst akzeptiert `Type` nur als String `"CPU"` oder `"GPU"`; numerische Enum-Werte funktionierten im Test nicht.
3. Er schreibt den gewählten 47-Byte-Block:
   - 16 `UpT`-Bytes mit alten Werten,
   - 15 `DownT`-Bytes (Zeilen 1–15) mit alten Werten,
   - 16 `Duty`-Bytes mit `2 × T_i`.
   CPU betrifft `0x0F00+i`, `0x0F11+i`, `0x0F20+i`; GPU `0x0F30+i`, `0x0F41+i`, `0x0F50+i`. `0x0F10`/`0x0F40` werden nicht geschrieben.
4. Der Custom-Modus bleibt aktiv; es gibt keine `0x07C5`/`0x07C6`/`0x0751`-Writes. Ein nachfolgendes `GET` liefert die aktualisierten Duty-Werte.

**Tabellen-Init bei Profilwechsel/Reset (Mock):**

- CPU- und GPU-Block werden jeweils mit 47 ECRW geschrieben, also insgesamt 94 pro vollständigem Durchlauf; die Reihenfolge innerhalb eines Blocks ist `UpT[i]`, `DownT[i+1]`, `Duty[i]` für `i=0..14`, dann `UpT[15]`, `Duty[15]`.
- Vorher wird `0x07C6` deaktiviert, nachher auf `0x04` gesetzt. Ein Reset kann 282 Writes erzeugen (jede der 94 Adressen dreimal in verschachtelten Durchläufen).

**Wichtige Offenlegung:** Das Wire-Format des `SET`-Pakets wurde anhand der UI-Metadaten rekonstruiert und durch gezielt gesendete MQTT-Nachrichten an den originalen Windows-Dienst experimentell bestätigt. Die tatsächliche Bedeutung der Tabellenwerte wurde anschließend durch lesende Erfassung und kontrollierte Experimente am physischen Gerät überprüft.

### 8.5 Performance-Profilwechsel und Fan-Tabellen-Neuinitialisierung

Ein Wechsel des Firmware-Performanceprofils (Enthusiast/Balanced/Manual) ist eine komplexe, mehrstufige Kette:

1. UI sendet eine `Fan/Control`-Aktion wie `OPERATING_GAMING_MODE`, `OPERATING_OFFICE_MODE` oder `OPERATING_CUSTOM_MODE`.
2. Der Dienst schreibt die Profil-/Performance-Register (`0x0743`, `0x0744`, `0x0751`, `0x0727`, `0x0726`) und/oder Modus-Bits.
3. Er deaktiviert `0x07C6`, schreibt die 16-Punkt-Tabellen für CPU und GPU, setzt ggf. `0x07C5` Split, und aktiviert `0x07C6` zuletzt.
4. Die UI liest den neuen Status über `Fan/Status` und zeigt den Modusnamen.

Die physische Entsprechung dieser Performance-Modi zeigte sich in F2: Ein physischer Tastendruck wechselte `0x0751` (`0x30→0x20→0xA0`) und `PL1L`/`PL2L` (`0x8C→0x4B→0x2D`) – ohne dass Linux ein Event sah. Die Firmware-Modi sind also EC-intern und nicht mit dem Linux-`power-profiles-daemon` gekoppelt; diese Trennung war ein wichtiger Befund für die spätere Produktgestaltung.

### 8.6 TUXEDO-Befehlsketten im Vergleich

Für die vergleichende Untersuchung wurden die öffentlichen TUXEDO-Control-Center- und Treiberquellen (TCC v3.1.4, `tuxedo-drivers` v4.26.1, historisches `tuxedo-keyboard` v3.2.14) sowie Upstream-Linux gelesen – ohne Installation oder Ausführung.

**TUXEDO-Ladeprofil (Klick bis EC):**

1. UI (Electron/Angular) ruft über D-Bus-Methoden des Daemons `com.tuxedocomputers.tccd` auf.
2. `ChargingWorker` speichert die Auswahl **zuerst** in `/etc/tcc/settings` und schreibt danach, falls nötig, den Sysfs-Pfad `/sys/devices/platform/tuxedo_keyboard/charging_profile/charging_profile`.
3. Der Kernel-Treiber (`uniwill_keyboard.h`) liest `0x07A6`, löscht Bits 5:4, schreibt die neue Profilnummer und schreibt das volle Byte über WMI oder direkte EC-Ports zurück.
4. Der Treiber führt keinen expliziten Readback im Setter durch; die GUI zeigt den gespeicherten Wert, nicht zwingend einen frischen EC-Readback. Der Sysfs-Show-Pfad liest den EC.
5. Beim AC-Adapter-Wechsel und nach Resume schreibt der Treiber den zuletzt geschriebenen Shadow-Wert erneut; TCC wird über `tccd-sleep.service` nach Resume neu gestartet und wendet die gespeicherte Einstellung an.

**TUXEDO-Prozentgrenze:**

1. TCC nutzt generische `power_supply`-Sysfs-Attribute (`charge_control_start_threshold`, `charge_control_end_threshold`, `charge_type`) der ersten Batterie.
2. Manuelles Speichern schreibt erst Start-, dann Endschwelle; Presets schreiben erst `charge_type`, dann End-, dann Startschwelle – jeweils separate D-Bus-/Sysfs-Aufrufe ohne Transaktion.
3. TCC speichert diese Schwellen nicht in `/etc/tcc/settings` und wendet sie nach Resume nicht erneut an.
4. Die eigentliche `0x07B9`-Implementierung stammt aus Upstream `uniwill-acpi.c`: Maske `0x7F`, Bit 7 erhalten, Wert 0 wird als 1 geschrieben, Lesewerte 0/>100 werden als 100 gemeldet; Probe schreibt bei ungültigem Wert `100`; Suspend sichert das volle Byte, Resume stellt die unteren 7 Bits wieder her. Beim AC-Reconnect wird `0x07B9` **nicht** wiederhergestellt.
5. TUXEDOs eigene Treiber enthalten keine `0x07D0`-Implementierung; `0x07D0` kommt in keinem der geprüften Open-Source-Repositories vor.

**TUXEDO-Lüfterregelung:**

1. TCC `FanControlWorker` läuft mit 1000-ms-Timeout, liest Temperaturwerte und berechnet aus Profil oder Custom-Kurve (1-°C-Interpolation) einen Sollwert.
2. Je nach Plattform schreibt er über `hwmon`-PWM (`fanN_pwm`, `fanN_pwm_enable`) oder über `tuxedo_io`-IOCTLs (manueller Modus, Lüftergeschwindigkeit, Temperatur).
3. Der `tuxedo-drivers`-Pfad initialisiert bei Bedarf die 96-Byte-Tabelle (`uw_init_fan`, Split-Bit, Custom-Enable) und schreibt danach pro Aufruf nur ein Duty-Byte (`0x0F20`/`0x0F50`) plus direkte PWM-Werte an `0x1804`/`0x1809` (`direct_fan_control`). Die Tabelle wird also **nicht** pro Sekunde neu geschrieben.
4. Upstream `uniwill-acpi.c` bietet nur Read-only-`hwmon` und keinen Lüfter-Schreibpfad.

**TUXEDO-Tastaturbeleuchtung:**

- TCC `LightingListener` nutzt LED-Klassen (`multi_intensity`, Helligkeit über UPower bzw. `brightness`) und erkennt zusätzlich ITE-HID- und `tuxedo_nb04`-Pfade.
- `tuxedo-drivers/uniwill_leds.h` nutzt für bestimmte Uniwill-Geräte EC-Register: RGB `0x0769`–`0x076B` (0..50 skaliert), Trigger `0x0767` Bit 5, Helligkeit `0x078C`; für ITE-8291-Tastaturen existiert ein separater `ite_8291.c`-Treiber mit SKU-spezifischen Farbkorrekturen („reduce pink“-Zweige).
- Upstream `uniwill-acpi.c` nutzt für Lightbar `0x0749`–`0x074B`/`0x07E3`–`0x07E5` und für weiße/RGB-Tastatur `0x0769`–`0x076B`/`0x078C`.

**TUXEDO-Performance:**

- `ODMProfileWorker` nutzt bevorzugt `platform_profile` (TUXEDO-Plattform oder ACPI), sonst `tuxedo_io`; `ODMPowerLimitWorker` schreibt TDP-Werte über `tuxedo_io`; `CpuWorker` setzt Governor/EPP in `/sys/devices/system/cpu`.

### 8.7 Gegenüberstellung der Befehlsketten

| Funktion | XMG Windows Control Center | TUXEDO Control Center + Treiber | Unsere Linux-Lösung |
|---|---|---|---|
| UI/IPC | UWP ↔ MQTT 13688 ↔ `GCUBridge` ↔ `GCUService` | Electron ↔ D-Bus `tccd` ↔ Worker | Rust/GPUI ↔ fest zugelassener Helper ↔ Unix-Socket-Dienst |
| EC-Transport | `ACPIDriverDll`/`UWACPIDriver` → ACPI `ECRR`/`ECRW` | `tuxedo_keyboard`/`uniwill_wmi` → WMI oder direkte Ports `0x8a..0x8e`; Upstream: ACPI `ECRR`/`ECRW` + 6 ms | ACPI `ECRR`/`ECRW` im Kernelmodul, 6 ms, Allowlist |
| Ownership | `0x0741 \|= 0x01` beim Start; Clear zuletzt beim Stopp | Probe/Resume setzt `0x0741=0x01`; WMI-Treiber hält es | Explizite Lease, maskiertes Bit 0, Zustandsklassen, Kernel-Watchdog |
| Ladeprofil | `0x07A6` RMW Bits 5:4; Registry-Wert beim Start | `0x07A6` RMW Bits 5:4; `/etc/tcc/settings`; Treiber-Shadow | `0x07A6` RMW Bits 5:4, Bits 0/3 erhalten, Ownership-Hold |
| Prozentlimit | Statische Metadaten `0x07B9`/`0x07D0`; im UI/Trace nicht genutzt | Generischer `power_supply`-Pfad; Treiber nur Upstream `0x07B9`; kein `0x07D0` | `0x07B9` blockiert, `0x07D0` verboten; kein Prozentregler |
| Fanarchitektur | Schreibt komplette Tabelle einmal; EC regelt autonom | Userspace-1-s-Regelkreis + einmalige Tabelleninitialisierung + direkte PWM-Writes | Native Firmware-Kurve: Konfiguration einmal, danach 0 Periodenwrites; Kernel übernimmt Restore/Watchdog |
| Tastatur-RGB | ITE HID `048d:600b` (HID-Berichte); EC-RGB nur als alternative Modellpfad-Metadaten | LED-Klasse/UPower, EC-RGB bei Uniwill, separater ITE-Treiber | Direktes natives ITE-HID-Backend, kein EC-RGB, kein NVRAM |

---

## 9. Vergleichende Analyse: XMG Windows, TUXEDO Linux und Upstream-Linux

### 9.1 TUXEDO-Softwarearchitektur

Das TUXEDO Control Center ist eine Electron-/D-Bus-Anwendung mit einem Systemdienst `tccd` und mehreren Workern. Für die Hardwareforschung waren besonders relevant:

- **`ChargingWorker`** für Ladeprofile und generische `power_supply`-Schwellen,
- **`FanControlWorker`** für zeitgesteuerte Lüfterkurven,
- **`LightingListener`** für LED-Klasse und TUXEDO-spezifische Pfade,
- **`ODMProfileWorker`/`ODMPowerLimitWorker`/`CpuWorker`** für Performance-Profile, TDP und CPU-Governor,
- **`StateSwitcherWorker`** für AC-/Batterie-abhängige Profilwechsel.

Die Konfiguration liegt in `/etc/tcc/settings`; der Dienst speichert Profil und Priorität vor dem Schreiben. Die hardwarenahen Pfade liegen in `tuxedo-drivers` (`uniwill_keyboard.h`, `uniwill_wmi.c`, `tuxedo_io.c`, `ite_8291.c` usw.) und im Upstream-Kernel (`uniwill-acpi.c`).

### 9.2 Hardwarezugriffe im Vergleich

| Aspekt | XMG Windows | TUXEDO Linux | Upstream Linux |
|---|---|---|---|
| EC-Zugriff | ACPI-Methoden über `INOU0000`, Treiber mit `AeiC`-Puffer | WMI/EC-Ports im `tuxedo_keyboard`/`uniwill_wmi`; `tuxedo_io` für native IOCTLs; Upstream ACPI `ECRR`/`ECRW` | ACPI `ECRR`/`ECRW` über Regmap, 6000 µs Delay |
| Lüfter schreiben | Eigener Dienst schreibt Tabellen/Control-Register | Userspace-Worker schreibt Sollwerte; Treiber schreibt Tabelle einmal + direkte PWM-Writes | Kein Schreibpfad, nur lesend `hwmon` |
| Lüfterregelung | EC-Firmware wertet Tabelle autonom aus | Userspace-Regelkreis (ca. 1 s) | Nur Telemetrie |
| Batterieprofil | `0x07A6[5:4]` über Dienst | `0x07A6[5:4]` über `tuxedo_keyboard`, gehalten per Treiber-Shadow | `charge_types` → `0x07A6[5:4]` (nur bei CHARGE_MODES) |
| Prozentlimit | Metadaten vorhanden, aber in UI/Trace nicht genutzt | Generischer `power_supply`-Pfad | `0x07B9[6:0]` (nur bei CHARGE_LIMIT) |
| RGB | ITE HID oder EC-RGB je Modell | LED-Klasse/EC/ITE-Treiber je Modell | Lightbar-/Tastatur-EC-Register |
| Performance | Vendor-WMI/EC-Modi, kein `platform_profile` | `platform_profile`/`tuxedo_io`, CPU-Governor | nur lesend hwmon, kein `platform_profile` |
| Persistenz | Registry + teils NVRAM-Felder (nicht verwendet) | `/etc/tcc/settings`, Treiber-Shadow | Kernel-Cache, Suspend-Snapshot |

### 9.3 Gemeinsamkeiten

- **Uniwill-Registerbasis:** Viele Register stimmen überein: `0x0741`, `0x07A6`, `0x07B9`, `0x078E`, `0x07C5`, `0x07C6`, `0x0751`, `0x0F00–0x0F5F`, `0x0464/0x0465`, `0x046C/0x046D`.
- **Bedienkonzepte:** Drei Ladeprofile (High/Balanced/Eco bzw. High Capacity/LongLife/Trickle), Split-Tabellen, Custom-Fan-Tabelle mit Enable-Bit, Fan Boost als Bit 6 auf `0x0751`.
- **Diagnosefallen:** Ältere `tuxedo-keyboard`-Versionen hatten einen `bool`-Fehler beim Speichern des Profils (`0x20` kollabierte zu `1`), was die Bedeutung einer korrekten Typisierung und eines Readbacks unterstreicht. Upstream schreibt beim Probe potenziell `0x07B9=100`; TUXEDO-Treiber schreiben weitere Register beim Probe. Beides war für unser fail-closed-Design eine Warnung, diese Treiber nicht blind zu laden.
- **Feature-Erkennung:** Bit 3 in `0x078E` wird bei TUXEDO/Upstream als Hinweis auf Charging-Profile-Support gelesen; auf unserem E24 ist `0x078E=0xEC`, also auch dieses Bit gesetzt. Das war ein nützlicher Hinweis, aber kein Beweis für eine bestimmte Firmware-Policy.

### 9.4 Unterschiede und ihre Bedeutung für die eigene Architektur

Die entscheidenden Unterschiede waren nicht nur kosmetisch:

1. **Firmware-managed vs. userspace-managed Fan-Kurve.** Der XMG-Windows-Trace zeigte, dass die 96-Byte-Tabelle einmal geschrieben wird und die EC-Firmware die Temperaturauswertung und PWM-Rampe übernimmt. TUXEDO verwendet einen 1-s-Userspace-Regelkreis und direkte PWM-Writes. Die philosophische Entscheidung für die eigene Linux-Implementierung – **native XMG-Firmware-Kurve als Konfiguration, kein dauerhafter PWM-Regelkreis** – folgte aus den physischen Beobachtungen der P2d-Reihe und dem Vergleich mit TUXEDO. Ein Kopieren des TUXEDO-Modells hätte die XMG-Eigenheit verfehlt.
2. **ITE-HID vs. EC-RGB.** TUXEDO-Treiber adressieren für viele Uniwill-Modelle EC-Register `0x0769`–`0x076B`. Auf dem E24 war der aktive Tastaturpfad dagegen `048d:600b` mit HID-Feature-/Interrupt-Reports. Ein EC-basiertes RGB-Modell hätte auf diesem Gerät nichts bewirkt.
3. **MQTT vs. D-Bus/Sysfs.** XMG nutzt einen lokalen MQTT-Broker mit JSON-Aktionen und einem Registry-/UWP-Kontext; TUXEDO nutzt D-Bus mit Sysfs-Zugriffen. Für die Protokollrekonstruktion bedeutete das: Die MQTT-Ebene war beim Original direkt beobachtbar, während bei TUXEDO die D-Bus-/Worker-/Sysfs-Kette statisch aus dem Quellcode lesbar war.
4. **Prozentlimit-Pfad.** TUXEDOs eigenes Stack implementiert keine Prozentgrenze; seine UI nutzt generische `power_supply`-Attribute, die nur existieren, wenn ein Treiber sie bereitstellt. Upstream `uniwill-laptop` implementiert `0x07B9` nur für ältere Deskriptoren mit `CHARGE_LIMIT`; der GM5IXxA-Deskriptor hat `CHARGE_MODES` und keinen Prozentpfad. Das erklärt, warum weder das XMG-Windows-UI noch die TUXEDO-Stack einen funktionierenden Prozentregler auf diesem Gerät zeigten – und warum die physische B3-Prüfung nötig blieb.
5. **Performance-Profil-Kopplung.** TUXEDO nutzt `platform_profile`/`tuxedo_io` und CPU-Governor/EPP. Auf dem E24 gab es kein `platform_profile`; der Performance-Knopf wirkte direkt im EC und war für Linux unsichtbar. Die eigene Lösung konnte daher nicht einfach an `platform_profile` anknüpfen, sondern musste die EC-Modi und die spätere optionale Kopplung an `power-profiles-daemon` getrennt behandeln.
6. **DMI-Gates und Probe-Nebenwirkungen.** Der GM5IXxA-DMI-Eintrag von Upstream matcht nur `TUXEDO`; ein `force=1` würde Charge-Limit sogar explizit ausschließen und weitere ungeprüfte Features aktivieren. TUXEDO-Treiber schreiben beim Probe zusätzliche Register. Beide Wege wurden verworfen; die eigene Lösung nutzt exakte DMI-/BIOS-/EC-Fingerprints und ein eigenes Allowlist-Modul.

### 9.5 Was die vergleichende Analyse für die Forschung bedeutete

Die TUXEDO- und Upstream-Quellen waren **kein Ersatz für physische Validierung**, aber ein unverzichtbarer Kompass:

- Sie lieferten Registerbedeutungen und Plausibilitätsprüfungen für `0x07A6`, `0x07B9`, `0x07C5`, `0x07C6`, `0x0741`, `0x0F00–0x0F5F` und die Duty-Skalierung `2 × Prozent`.
- Sie zeigten, wie eine sichere Tabelleninitialisierung aussehen kann (Split setzen, Tabelle schreiben, Enable zuletzt) und welche Fehler historische Treiber hatten.
- Sie dokumentierten die DMI-/Feature-Erkennung und die Gefahr von Probe-Writes.
- Sie machten die Architekturunterschiede sichtbar: XMG-E24-Firmware regelt Lüfter autonom und nutzt ITE-HID für RGB; TUXEDO regelt Lüfter im Userspace und nutzt teils EC-RGB.
- Sie halfen, die eigenen Messergebnisse einzuordnen: Übereinstimmende Registeradressen erhöhten die Konfidenz; abweichendes Verhalten (z. B. `0x046B`, `0x07D0`, Tabellenlayout) wurde als modell-/firmwarespezifisch markiert und physisch geprüft.

---

## 10. Quellenabgleich und Validierungskaskade

### 10.1 Quellenmatrix zentraler Erkenntnisse

| Erkenntnis | Statische Quellen | Dynamische/VM-Quellen | Unabhängige Referenz | Messungen am Gerät | Status |
|---|---|---|---|---|---|
| EC-Zugriff über `INOU0000` `ECRR`/`ECRW` | Windows-Treiber, ACPIDriverDll | bindet `INOU0000`, Aufrufe im Trace | Live-AML, Upstream | T2/T3-Probes, Module | bestätigt |
| `ECRR`/`ECRW` ohne Adressprüfung/Delay | Live-AML-Disassembly | – | Upstream nennt 6 ms Aufrufer-Delay | Kernel-Allowlist nötig | bestätigt |
| `0x0741` Bit 0 = Ownership/manual | Windows-Konstanten/Methoden | Start-RMW `current\|1`, Clear zuletzt | AML/Upstream/TUXEDO | Read-only `0x04`, P2a `0x04→0x05→0x01→0x00` | bestätigt |
| `0x07A6[5:4]` = Ladeprofil; ohne Ownership flüchtig | Windows-Metadaten | Profil-RMW im Trace | Upstream/TUXEDO | P1-Reversion; P2b/Phase 40 mit Ownership | bestätigt |
| `0x07B9[6:0]` = CGLM, aber kein harter 80-%-Stopp | AML, Windows, Upstream | 0 Zugriffe in VM | Upstream-Warnung | B3-1/B3-2: Taper ~1,05 A, weiter `Charging` | Semantik teilweise offen; produktiv gesperrt |
| `0x07D0` = unterer Schwellwert? | nur Windows-Konstante | 0 Zugriffe | in Open Source nicht vorhanden | immer `0x00`, nie geschrieben | ungeklärt/verboten |
| Fan-Tabelle `0x0F00–0x0F5F`, Split `0x07C5[7]`, Enable `0x07C6[2]` | Windows-Metadaten | Init-/SET-/Profilfolgen | TUXEDO/Upstream-Layout | Zero-Table; P2c-Fehler ohne Split, P2c/P2d-Erfolg | bestätigt |
| XMG-Tabellenabbildung (verschobene UpT/DownT) | Vendor-JSON + UI | Testwerte im Trace | TUXEDO-Layout nur als Referenz | P2d7–P2d9A Abwärtsübergänge; P39F Hysterese | bestätigt |
| Autonome Firmware-Temperaturregelung | – | einmaliger Tabellenwrite | – | P2d7/8/9A: 0 Host-Schreibzugriffe während Übergängen | bestätigt (Abwärts + CPU-Hysterese); Aufwärtsdetails offen |
| Fan Boost `0x0751` Bit 6; `0x0767` nicht nötig; `0x0768` Status | Windows-Konstanten | UI-Toggle schreibt Bit 6 | Upstream | FB1, FB2a, Produkt-T1/T2 | bestätigt |
| `0x046B` = PL2L; zweiter Lüfter `0x046C/0x046D` | Live-AML vs. Windows-Konflikt | – | Upstream | F2 | bestätigt |
| `0x04A2` Batterietemperatur | Windows-Konstante | 0 Zugriffe | unklare TUXEDO-Notiz | Rohwerte uneinheitlich | ungelöst |
| RGB-Pfad ITE `048d:600b` | Windows-Konstanten/PDB | UI-Metadaten | TUXEDO ITE-Treiber (andere Modelle) | T1/T5a, B0/B1, USB-Passthrough, Effekte/UserMode/Musik | bestätigt; NVRAM-Save offen |
| TUXEDO DMI/force ungeeignet | Upstream/TUXEDO-Code | – | `modinfo`-Aliase | nie geladen/forciert | bestätigt |
| Firmware-Image nicht extrahierbar | AFU-Analyse | – | – | Live-ACPI-Capture als Alternative | negatives Ergebnis, akzeptiert |

### 10.2 Wie eine Erkenntnis zur nächsten führte

Die Forschungsrichtung war keine lineare Checkliste, sondern eine Kette von durch Widersprüche ausgelösten Kurskorrekturen:

**Batterie-Kette:** Die statische Analyse lieferte `0x07B9` als naheliegende Ladegrenze. Der erste physische Test wurde durch eine einzelne Thermalspitze abgebrochen; die Untersuchung dieses Abbruchs führte zur Entdeckung des hohen Monitoring-Overheads und zu einer differenzierten Temperaturüberwachung mit persistentem lesende Telemetriemodul. Der zweite B3-Test zeigte, dass `0x07B9=0x50` keinen harten Stopp erzeugt. Die TUXEDO-/Upstream-Analyse rückte `0x07A6` als natives Profil in den Fokus. Der P1-Test ohne Ownership scheiterte durch sofortige Reversion. Die Windows-VM lieferte die Ownership-Reihenfolge `0x0741 |= 1` vor `0x07A6`. Daraus folgte P2a (Ownership allein), dann P2b (Ownership + Profil), schließlich die vollständigen Ladekurven in Phase 40/40B. Diese widerlegten die ursprüngliche Annahme einer messbaren Eco-Drosselung: Alle Profile zeigten denselben 80-%-Stromschritt. Das Ergebnis – native Profile funktional, prozentuale Grenze nicht verfügbar – war nur durch diese gesamte Kette möglich.

**Fan-Kette:** Die Windows-Trace zeigte das Muster „Tabelle schreiben, Enable zuletzt“, aber die physische Erfassung ohne Schreibzugriff ergab eine komplett nullgefüllte Tabelle. Der erste P2c-Versuch scheiterte am fehlenden Split-Bit und falschen Zeilenannahmen. Die Korrektur mit TUXEDO-Universal-Layout und korrekt gesetztem `0x07C5`-Bit 7 machte beide Lüfter erstmals kontrollierbar. Die wiederkehrenden Post-Restore-Stopps des zweiten Lüfters verhinderten eine vorschnelle „sofort wiederhergestellt“-Behauptung und führten zu getrennten Zuständen für sofortige, verzögerte und unqualifizierte Kühlung. Die festen Profile zeigten unabhängige CPU-/GPU-Kanäle und die Möglichkeit des In-place-Updates. Die native Kurvenbeobachtung mit Null Host-Schreibzugriffe etablierte die Firmware-Autonomie. Die Aufwärtstransition scheiterte zunächst an zu schwacher Last, dann an einer Grenzwertgleichheit und schließlich an einem Sicherheitsabbruch; erst die spätere gestufte E-Core-Last und das v4-Profil schlossen die CPU-Hysterese. Jede Stufe baute auf der vorherigen auf.

**RGB-Kette:** Die ersten physischen Tests waren auf `0x88` und Helligkeit 0/8 begrenzt. Die statische Hoffnung auf ein einfaches Farbprotokoll zerschellte an der Weiß-Beobachtung: `FFFFFF` erschien rosa, während die Primär- und Sekundärfarben korrekt waren. Die Isolierung der Befehle und die Windows-UserMode-LUT zeigten, dass das normale Farbprotokoll unverändert sendet und nur der UserMode-Pfad fünf exakte Werte ersetzt. Der entscheidende Durchbruch kam erst durch echtes USB-Passthrough der unveränderten Windows-Software auf die reale Tastatur: Der vollständige Feature-/OUT-Verkehr wurde sichtbar. Die Musikfunktion wurde zunächst als Skalarlevel fehlinterpretiert; die Erkenntnis, dass die `usbmon`-Textausgabe nur 32 Byte zeigte, führte zur Binäraufzeichnung und zur korrekten 64-Byte-Planarzeile. Der exakte Replay bestätigte das Protokoll; die PipeWire-`object.serial`-Korrektur machte die Audiokette funktionsfähig.

### 10.3 Vom ersten Befund zum Hardwaretest

Bei neuen Hardwarefunktionen ging ich in mehreren Schritten vor:

1. **Lesezugriffe:** Zuerst wurden Register gelesen, Unterschiede zwischen Quellen dokumentiert und ein reproduzierbarer Baseline-Zustand erfasst.
2. **Statische und vergleichende Analyse:** Windows-Metadaten, Live-AML, TUXEDO-/Upstream-Code und Vendor-JSON wurden auf Übereinstimmungen und Widersprüche geprüft.
3. **Dynamische VM-Simulation:** Das Originalprogramm oder ein eigener Testcode arbeitete gegen ein passives EC-Modell, um Reihenfolgen, Adressen und Datenformate zu beobachten.
4. **Offline-Implementierung und Tests:** Der neue Code entstand mit Unit-Tests, C-Harnesses und Fault-Injection, zunächst ohne Hardwarezugriff.
5. **Nicht-aktivierende Integration:** Module wurden geladen, gebunden, über Sysfs angesprochen und wieder entladen, ohne einen EC-Schreibzugriff auszulösen. Dadurch wurden Loader-, Rechte-, Protokoll- und Recovery-Fehler gefunden, bevor Register verändert wurden.
6. **Einzelnes, begrenztes physisches Experiment:** Nur eine klar umrissene Operation mit fester Allowlist, Zeit-/Write-Budget, unabhängigem Watchdog und Abbruchkriterien.
7. **Unabhängige Nachprüfung und Archivierung:** Nach jeder Operation wurden Register, Telemetrie, Kühlung und Logs geprüft; Rohdaten und Hashes wurden archiviert, Abweichungen klassifiziert. Bei Fehlern wurde nicht automatisch wiederholt.

Diese Kaskade erklärt, warum viele Softwarefehler (z. B. `finit_module`-EFAULT, Short-Write, bool-Truncation) vor oder ohne Hardwarewirkung gefunden wurden – und warum die wenigen Hardwarefehler, die auftraten, sicher abgefangen werden konnten.

### 10.4 Aufgelöste Widersprüche und offen gebliebene Fragen

**Aufgelöst:**

- `0x046B` war im Windows-Metadata als zweites Fan-Byte annotiert; Live-AML zeigte `PL2L`; F2 bestätigte den zweiten Lüfter bei `0x046C/0x046D` und `PL1L/PL2L` bei `0x046A/0x046B`.
- `0x07A6` ohne Ownership schien zunächst zu „funktionieren“ (Modul-Readback `0x21`), wurde aber von unabhängiger Telemetrie widerlegt; die VM lieferte die Ownership-Erklärung, P2a/P2b bestätigten sie.
- Eco schien bei 80 % den Ladestrom zu halbieren (Phase 40); die vollständige High-Baseline in Phase 40B zeigte denselben Stromschritt und widerlegte die Eco-spezifische Attribution.
- Die 96-Byte-Fantabelle war physisch `00×96`, im VM-Mock aber `0xFF`/`0xFE`/`0x00`; die Diskrepanz wurde als Mock-Initialisierung erklärt und nicht als Firmware-Default übernommen.
- Die Windows-Treiber konvertierten Methodennamen scheinbar falsch (`BRMM` usw.); die Big-Endian-Packung zu AML-Namesegs (`MMRB` usw.) löste den Widerspruch auf.
- Die Windows-VM zeigte kein `0x07B9`/`0x07D0`; die statische Metadatenexistenz wurde dadurch nicht ungültig, aber als „in dieser E24-Instanz nicht genutzter Pfad“ eingeordnet.

**Offen geblieben:**

- exakte Semantik von `0x07B9`/`0x07D0` auf dieser EC-Revision,
- Ursache des Reststroms unter Balanced/Eco bei `Full`,
- exakte Fan-Vergleichsoperatoren, Filterung und Sensorquelle,
- kausale Ursache des transienten Sekundärlüfter-Stopps nach Restore,
- Bedeutung der Fremdbits an `0x07C5`/`0x0741`,
- Batterietemperatur-Rohwert `0x04A2`,
- RGB-NVRAM-Speicherverhalten und vollständige Byte-Semantik einiger RGB-Befehle,
- originaler Windows-Musikalgorithmus.

---

## 11. Hypothesen, Fehlversuche und technische Durchbrüche

Dieser Abschnitt beschreibt die wichtigsten Irrwege und Wendepunkte auf der physischen Seite. Gerade die gescheiterten Annahmen erklären, warum die spätere Architektur so aussieht, wie sie aussieht.

### 11.1 Batterie: Warum der 80-%-Ladestopp nicht funktioniert

#### Versuch B3: `0x07B9 = 0x50`

Die naheliegende Hypothese war: `0x07B9` enthält die obere Ladegrenze in Prozent; ein Schreiben von `0x50` (80) sollte den Ladevorgang bei 80 % stoppen, und `0x00` sollte ihn wieder freigeben. Ein minimales, auf genau diese eine Adresse begrenztes Kernelmodul wurde entworfen.

Der erste bestätigte Versuch (B3, 18.12.) schrieb einmal `0x50` und wurde kurz darauf durch die Sicherheitsrichtlinie abgebrochen: Eine Thermalzone meldete `96,0 °C` gegen eine Schwelle von `90,0 °C`. Die automatische Wiederherstellung hatte in diesem Moment noch einen Softwarefehler (nicht initialisierte Restore-Flags), sodass manuell nachgeprüft und `0x07B9 = 0x00` bestätigt wurde. Der Akku lud weiter.

Die anschließende Ursachenanalyse war lehrreich:

- Die Temperaturen zeigten wiederkehrende kurze Spitzen bis 98/99 °C bei niedriger Package-Leistung, mit erheblichen Abweichungen zwischen `coretemp` und `x86_pkg_temp` (bis 35 °C).
- Der alte Monitoring-Aufbau mit wiederholtem Modul-Laden/-Entladen verbrauchte etwa **48 % eines CPU-Kerns**. Das war ein erheblicher Störfaktor für die Messung.
- Ein Intel i9-14900HX mit 100 °C Tjmax reagiert auf kurze Turbo-Spitzen schnell; einzelne 1-s-Spitzen sind nicht automatisch ein Kühlungsversagen.
- Gleichzeitig durfte man die Schwelle nicht einfach anheben. Die Lösung war eine **differenzierte Policy**: sofortiger Abbruch bei 100 °C oder `crit_alarm`, 98 °C für mindestens 1 s, 95 °C für 5 s, 90 °C für 20 s, Sensor-Diskrepanz ab 20 °C für 1 s; isolierte kurze Abweichungen werden als Warnung protokolliert.

Ein neuer Ansatz mit persistentem lesende Telemetriemodul reduzierte den Monitoring-Overhead auf etwa 0,6–1,1 % eines Kerns. Parallel wurde ein Thermik-Referenzbenchmark gefahren: Schon **ein** einfacher CPU-Busy-Loop mit nur 3,5–4,9 % Gesamtauslastung und 31–35 W Package-Leistung trieb die heißesten Kerne innerhalb der ersten Sekunde auf 94–97 °C und hielt sie dort rund 20 s – unter Power Saver, Balanced und Performance gleichermaßen. Die Lüfterdrehzahl begann erst nach 2,7–3,7 s zu steigen, erreichte 50 % der Rampe nach etwa 11 s und 90 % nach etwa 19–20 s. Der Package-Throttle-Zähler stieg um 1.894–2.095 Ereignisse. Das war ein starkes Argument dafür, dass die Software-Thermik nicht durch Schönfärberei, sondern durch konservative, abgestufte Grenzen sicher bleiben muss.

Der zweite B3-Versuch mit `0x07B9 = 0x50` startete bei 76 % Ladezustand. Der Akku lud mit ~2,07 A bis 80 %. Dann geschah **kein physischer Ladestopp**: Der Strom fiel auf etwa 1,02–1,05 A, der Status blieb `Charging`, UPower meldete weiter Ladeleistung. Nach 120 s Wartezeit ohne Stopp brach der Supervisor ab; die Wiederherstellung schrieb `0x07B9 = 0x00`, und der Akku lud anschließend bis 81 % und darüber. Es gab insgesamt nur zwei `0x07B9`-Schreibzugriffe.

**Schlussfolgerung:** `0x07B9 = 0x50` ist auf diesem E24/EC 1.23 kein harter 80-%-Ladestopp. Ob die Firmware eine Taper-/Hold-Semantik nutzt, eine andere Bedingung verlangt oder den Wert anders interpretiert, blieb offen.

#### Versuch P1: `0x07A6` ohne Ownership

Als Nächstes rückte das native Ladeprofil in den Fokus: `0x07A6` Bits 5:4, High Capacity `00`, Balanced `01`, Eco/Stationary `10`. Der P1-Versuch schrieb einmal `ECRW(0x07A6, 0x21)` – also Eco mit erhaltenem Bit 0 – **ohne** Ownership zu setzen.

Das Modul las unmittelbar danach `0x21` zurück. Doch die unabhängige Telemetrie sah das Profil nie: Beim Timeout stand wieder `0x01`. Aus der Timing-Analyse ergab sich, dass die Rücknahme sehr wahrscheinlich innerhalb der ersten Sekundenbruchteile nach dem Schreiben erfolgte. Kein ACPI-, WMI-, Kernel- oder Userspace-Ereignis korrelierte damit.

Die VM-Traces lieferten den entscheidenden Hinweis: Das Windows-Control-Center setzt beim Start zuerst `0x0741 |= 0x01`. Die Hypothese H1 lautete daher: **Die Firmware akzeptiert und hält `0x07A6` nur, solange Ownership aktiv ist.** Das war plausibel, aber noch nicht bewiesen.

#### P2a: Ownership allein

Der erste physische P2a-Lauf scheiterte zunächst an zwei Softwarefehlern, die nichts mit der Hardware zu tun hatten:

1. Der geschützte Modulloader übergab `finit_module` einen NULL-Zeiger als Parameterstring; der Kernel quittierte das mit `EFAULT` (errno 14), bevor überhaupt ein Modul lief.
2. Nach der Korrektur trat ein Sysfs-Rückgabewertfehler auf: Der Parser kürzte Zeilenumbrüche aus dem Puffer und gab dann die verkürzte Länge zurück; der Supervisor wertete das als Short Write.

Nach beiden Korrekturen und erneuter Validierung lief der eigentliche P2a-Versuch erfolgreich: `0x0741 0x04 → 0x05`, Beobachtung `0x05 → 0x01` (Firmware löschte Bit 2), maskierte Freigabe `0x01 → 0x00`. Ownership war damit als steuerbarer Zustand bestätigt.

#### P2b und die Batterie-Euphorie

P2b-1 zeigte: Unter Ownership blieb `0x07A6 = 0x21` über die Beobachtungsdauer stabil; die Rückgabe auf `0x01` gelang; Ownership wurde zuletzt freigegeben. Die Charging-Beobachtung wurde jedoch durch einen Thermal-Alarm abgebrochen.

P2b-2 lief etwa 230 s, bis erneut ein Thermal-Signal (CPU-Package 97 °C bei gleichzeitig normalen anderen Sensoren und einem Throttle-Zähler-Sprung) zum Abbruch führte. Die Kernel-Recovery arbeitete korrekt: zuerst Profil `0x07A6` zurück, danach Ownership freigeben. In diesem Fenster fiel bei 80 % derselbe Stromschritt von ~2,07 A auf ~1,02 A auf. Eine Euphorie wäre an dieser Stelle fehl am Platz gewesen – denn ein Vergleich mit archivierten **uneingeschränkten** Ladevorgängen zeigte denselben Schritt bei `0x07B9 = 0x00` und High Capacity. Die Attribution an Eco war damit nicht haltbar.

#### Phase 40/40B: Die vollständige Vermessung

Erst die vollständigen Ladekurven über alle drei Profile brachten Klarheit:

| Profil | Beobachteter Bereich | Verlauf | Befund am Ende |
|---|---|---|---|
| High Capacity (`0x07A6`: `00`, raw `0x01`) | 73 → 100 % | unter 80 % ~2,040 A; bei 80 % Übergang auf ~0,99–1,02 A; danach Taper bis 100 % | bei 100 % `Full`, 0 mA, 16,560 V |
| Balanced (`0x07A6`: `01`, raw `0x11`) | 74 → 100 % | unter 80 % ~2,074 A; bei 80 % Übergang auf ~0,85–1,05 A; 80–89 % ~1,02–1,05 A; Taper analog | `Full`, aber ~306–340 mA Reststrom/Trickle |
| Eco (`0x07A6`: `10`, raw `0x21`) | 74 → 95 % + 95 → 100 % | unter 80 % ~2,074 A; bei 80 % Übergang auf ~1,02–1,05 A; Taper 80–95 % analog; Topoff 95–100 % von ~646–748 mA auf ~306–408 mA fallend | `Full`, ~306 mA Reststrom |

Alle drei Läufe: `charge_full = charge_full_design = 6,4 Ah`, 0 Zyklen, Batterie-Alert 0, kein Sprung der Anzeige auf 100 %, keine Kapazitätsreskalierung, **kein harter Stopp bei 80 %**.

Daraus folgte die endgültige, unbequeme Schlussfolgerung:

- Die native Profilsteuerung über `0x07A6` funktioniert technisch reproduzierbar unter Ownership, Readback und Recovery.
- Die Profile zeigen auf diesem E24/EC 1.23 **keine messbare Begrenzung von Ladestrom oder Kapazität** bis 100 % im Vergleich zu High Capacity. Der einzige beobachtete Unterschied ist ein Reststrom bei `Full` für Balanced/Eco (~306–340 mA) gegenüber 0 mA bei High. Der Firmware-Algorithmus dahinter ist unbekannt.
- Der prozentuale Pfad `0x07B9` bleibt gesperrt; `0x07D0` und NVRAM sind verboten.
- Die ursprünglich gewünschte frei einstellbare Ladegrenze ist auf diesem Gerät **nicht verfügbar**. Die Anwendung zeigt das ausdrücklich als „Unsupported / Blocked“ an und bietet keinen Prozentregler.

Ein erfolgreicher Registerzugriff ist noch kein Nachweis für einen wirksamen Ladestopp. Deshalb enthält LCC keinen Prozentregler für dieses Gerät.

### 11.2 Lüfter: Vom Zero-Table über die Split-Falle zur autonomen Firmwarekurve

#### Die erste Falle: eine Tabelle aus Nullen

Die Erfassung ohne Schreibzugriff des Fan-Tabellenbereichs ergab 96 Nullen. Ein naiver Ansatz hätte diesen Bereich nun „initialisiert“ und Custom-Control aktiviert. Das hätte bedeutet, die Firmware mit Temperaturgrenzen von 0 °C und Duty-Werten von 0 % zu konfrontieren – ein potenziell gefährlicher Zustand. Die Regel lautete daher von Anfang an: **niemals eine unvollständige oder nullgefüllte Tabelle aktivieren.**

Die Windows-Traces lieferten das erwartete Grundmuster: Ownership setzen, Split setzen, Tabelle schreiben (während Custom-Control deaktiviert ist), Custom-Control zuletzt aktivieren. Die Umkehrung beim Restore: zuerst Custom-Control deaktivieren, Split zurück, Tabelle leeren/zurücksetzen, Ownership zuletzt freigeben.

#### Der erste P2c-Versuch scheitert

Der erste P2c-Versuch wollte eine 100-%-Kühlungstabelle schreiben. Beim Aktivieren brach der zweite Lüfter sofort ein: von etwa 2.601 RPM auf 927 RPM bei PWM 0. Der Schutz triggerte korrekt und stellte alles zurück.

Die Analyse fand zwei Ursachen:

1. **Split-Bit fehlte.** `0x07C5` Bit 7 (Wert `0x80`) war nicht gesetzt; der Ausgangswert `0x20` blieb unverändert. Die geschriebenen CPU-/GPU-Tabellen wurden von der Firmware in diesem Modus offenbar nicht so verwendet, wie erwartet.
2. **Falsches Zeilenlayout.** Die verwendete Annahme über die Reihenfolge von Start-/End-Temperaturen und Duty-Spalten passte nicht zum tatsächlichen XMG-Verhalten. Die aus dem TUXEDO-Treiber bekannte Universal-Tabelle mit 16 Zeilen, einer breiten Zeile und 15 Fallback-Zeilen auf 100 % war die bessere Referenz, musste aber korrekt in die XMG-Semantik übersetzt werden.

Der überarbeitete P2c-Lauf mit Split `0x20 → 0xA0`, vollständiger 96-Byte-Tabelle und anschließendem Enable `0x07C6 0x00 → 0x04` funktionierte im aktiven Fenster:

- Beide Lüfter stiegen symmetrisch von ~2.610 RPM/PWM 70 auf **5.765 / 5.734 RPM bei PWM 200/200**.
- Der Zustand wurde 120,59 s lang gehalten; 49 Beobachtungssamples, 17 Tabellenprüfungen, keine Alarme.
- Die Temperaturen lagen bei EC 55–67 °C, CPU-Package 54–63 °C und GPU 45,7–54,0 °C.
- 198 ECRW-Schreibzugriffe entsprachen exakt dem geplanten Muster.

#### Das wiederkehrende Rätsel nach der Wiederherstellung

Nach dem regulären Restore tauchte bei vielen Läufen ein wiederkehrendes Phänomen auf: Die erste Probe nach der Rückkehr zur Automatik zeigte beim zweiten Lüfter `PWM 0` und eine fallende Drehzahl, während der erste Lüfter noch mit hoher Drehzahl auslief. Der Schutz wertete das zunächst als `secondary_fan_drop` und brach die Nachbeobachtung ab.

Die Ursache blieb zunächst offen:

- Passive Cooling war im BIOS aktiviert; die Firmware darf Lüfter bei sehr niedrigen Temperaturen anhalten. Die Software-Grenze von 50 °C war eine konservative Annahme, kein Firmware-Vertrag.
- Aber der beobachtete Zustand war asymmetrisch: ein Lüfter bei 5.500 RPM, der andere bei 0 RPM, bei EC 55 °C und CPU 54 °C – also nicht einfach „beide aus bei kalt“.
- Spätere nur lesend-Beobachtungen zeigten, dass der zweite Lüfter oft nach einiger Zeit autonom wieder anlief, typischerweise im Bereich GPU ~49–50 °C. Bei einem präzise beobachteten Ereignis: `PWM 50 / RPM 0` bei GPU 49,93 °C, physische Drehung 2,985 s später bei GPU 49,99 °C.
- Ein Abschalten von Passive Cooling im BIOS beseitigte das Muster nicht.
- In 12 solchen Ereignissen begann der zweite Lüfter irgendwann wieder zu drehen; die exakte Ursache – temperatur-/zustandsabhängige Firmware-Policy, Hysterese, Zero-Table-Effekt oder Timing – blieb aber **nicht kausal bewiesen**.

Für die Anwendung ergaben sich daraus folgende Anforderungen an die Kühlungsbewertung:

- Ein **kommandierter Stall** (`PWM > 0` und `RPM < 300` über mindestens drei aufeinanderfolgende Samples) bleibt ein harter Fehler.
- Ein transienter sekundärer Stillstand mit autonomer Wiederaufnahme wird nur dann toleriert, wenn frische Telemetrie, Zustandsinvarianten, keine unerwarteten Writes und eine ausreichende rotierende Beobachtungsstrecke vorliegen.
- Sofortige Automatik-Wiederherstellung wird nicht als garantiert behauptet; die Zustände „sofort verifiziert“, „verzögert unabhängig verifiziert“ und „nicht qualifiziert“ bleiben getrennt.

#### Feste Duty-Werte und unabhängige Kanäle

Nach der sicheren Basis folgten kontrollierte feste Profile:

- **80:80**: Beide Lüfter erreichten PWM-Rohwert 160/160 nach etwa 35,5 s und hielten ihn stabil; RPM etwa 4.856–4.889.
- **60:80** und **80:60**: Der erste Lüfter folgt der CPU-Spalte (`0x0F20`), der zweite der GPU-Spalte (`0x0F50`). Die Kanäle sind unabhängig steuerbar; die Annahme „beide immer gleich“ war damit widerlegt.
- **In-place-Update**: Ausgehend von 60:80 auf 80:80 wurde nur der 47-Byte-CPU-Block während aktivem Custom-Control geschrieben; 245 ECRW-Schreibzugriffe, davon nur die geplante Änderung an `0x0F20`. Der erste Lüfter erreichte PWM 160 nach 13,56 s. Die Rückrichtung 80:80 → 60:80 funktionierte ebenfalls kontrolliert; die Ablösung begann nach 3,732 s, der Zielwert wurde bei 13,58 s erreicht. Damit war die konservative „Disable → 96 Byte schreiben → Enable“-Regel als **Forschungsgrenze**, nicht als zwingende Firmware-Anforderung erkannt – die Windows-Referenz macht es ebenfalls in-place.

#### Die native Kurve: Temperaturregelung durch die Firmware

Der eigentliche Durchbruch für die Lüftersteuerung war die Entdeckung, dass eine korrekt kodierte Tabelle nicht einfach nur feste Duty-Werte abspielt, sondern die EC-Firmware die Temperaturgrenzen selbst auswertet. Die ersten am Gerät bestätigten Abwärtsübergänge (P2d-7 bis P2d9-A) zeigten:

- **GPU-Kanal (P2d9-A):** Start bei PWM roh 180 (90 %), Ablösung bei Kandidatenwert `0x044F` von 46 auf 45, Rampe `180 → 176 → 168 → 160` über 5,27 s, Plateau bei 160 über 62 Samples/153,8 s.
- **CPU-Kanal (P2d9-A):** Ablösung, als `0x043E` erstmals 55 °C zeigte (konfiguriertes `DownT = 56`), Rampe `180 → 179 → 169 → 161 → 160`, stabiler Zielwert nach 4,6 s, Plateau 46 Samples/113,6 s.
- **Null Host-Schreibzugriffe** während der gesamten Beobachtungsfenster.
- Die Korrelation des GPU-Kandidaten `0x044F` mit der NVIDIA-Temperatur lag bei r ≈ 0,995; die Differenz betrug etwa 1,0–2,6 °C. Der exakte Firmware-Sensor und die Einheiten blieben aber ungeklärt – `0x044F` ist ein stark korrelierter Kandidat, kein bewiesener Messwert.

Die Aufwärtsrichtung erwies sich als experimentell schwierig:

- Ein 5-%-Lastversuch auf einem Kern (P2d9-B) hob die EC-Temperatur nicht messbar an und löste keinen Übergang aus.
- Eine adaptive Kalibrierung mit 24 physischen Kernen bei 100 % für etwa 30 s erzeugte eine EC-Erhöhung von ~3,4 °C bei ~28–29 W RAPL.
- Mit `UpT = 58` erreichte dieser Lastversuch exakt 58 °C in vier Samples, löste aber **keinen** Aufwärtsübergang aus (Gleichheit statt Überschreitung).
- Mit `UpT = 57` brach die bestehende Sicherheitsschwelle `temp_upward_trend` nach 6,255 s ab, als die Systemzonen von 55 über 56 auf 57 °C stiegen. Der Versuch ist ein dokumentierter Sicherheitsabbruch, kein Firmwareversagen.

Erst mit einem späteren, gestuften E-Core-Workload und dem Profil `diagnostic_xmg_v4_cpu64_60` (CPU `UpT 64`, `DownT 60`) gelang der vollständige Nachweis in derselben Custom-Sitzung:

- Start auf unterem Plateau `raw 160` bei EC 59–60 °C.
- Nach gestufter Last: Ablösung nach oben bei EC 66 °C (bei 64 °C noch keine Ablösung), Rampe über 5,41 s bis `raw 180`, sechs stabile obere Samples.
- Nach Lastende: Ablösung nach unten bei EC 59 °C (bei 60 °C noch `raw 180`), Rampe über 6,38 s bis `raw 160`, zehn stabile untere Samples.
- Während der gesamten 211 Beobachtungssamples und beider Übergänge blieb der ECRW-Zähler konstant bei 99.

Offen bleibt: Die exakte Vergleichssemantik (`>` versus `>=`, `<` versus `<=`) wurde nicht auf einzelne Gradstufen diskriminiert; der GPU-Kanal wurde nicht in derselben Vollständigkeit auf Hysterese untersucht; die obere Plateauphase war mit etwa 2,7 s kurz. 

### 11.3 RGB: Von der statischen Vermutung zur echten Windows-Protokollaufzeichnung

Die Tastaturbeleuchtung war das erste Gebiet, auf dem früh nur lesend bzw. sehr eng begrenzte aktive Tests möglich waren – und gleichzeitig das Gebiet, auf dem statische Vermutungen am längsten in die Irre führten.

#### Frühe Meilensteine

- **T1:** Die Statusabfrage `0x88` über HID Feature Report funktionierte physisch. Antwort: `80 22 03 00 00 00 00 00`.
- **T5a:** Die Helligkeitsstufe `0x09` wurde für die Werte 0 und 8 verifiziert: Ausgangszustand, Setzen auf 8, 5 s Halten, exakte Rückkehr auf 0. Die Rückmeldung nach dem Setzen zeigte die erwartete Änderung; der physische Test bestätigte die Helligkeitsänderung.
- Weitere Helligkeitsstufen, Farben und Effekte blieben zunächst gesperrt, weil die ursprüngliche Farbe/der ursprüngliche Effekt über `0x88` nicht lesbar und damit nicht sicher wiederherstellbar war.

#### Die White-Baseline-Überraschung

Die Versuche, eine bekannte weiße Baseline herzustellen, liefen auf ein hartnäckiges Phänomen:

- Ein zusammengesetzter Stage-C0-Versuch mit drei Schreibbefehlen (Farbe, Effekt, Helligkeit) erzeugte **pink/hellmagentafarbenes** Licht statt Weiß. Weil drei Befehle gruppiert waren, ließ sich die Ursache nicht isolieren.
- Die anschließende Einzelbefehl-Discovery schrieb sieben Farben isoliert: Rot, Grün, Blau, Gelb, Magenta und Cyan wurden als korrekt bestätigt; **nur Weiß (`FFFFFF`) erschien rosa**. Eine einfache Kanalvertauschung war damit ausgeschlossen.
- Die Windows-Software sendet Weiß auf dem normalen Farbpfad `0x14` unverändert. Erst der **UserMode-Pfad** besitzt eine diskrete Lookup-Substitution für exakt fünf Eingabewerte:

| Angefordert | An HID übertragen |
|---|---|
| `(255, 255, 255)` | `(125, 255, 185)` |
| `(255, 165, 0)` | `(255, 125, 0)` |
| `(255, 255, 0)` | `(210, 255, 0)` |
| `(0, 255, 255)` | `(0, 130, 255)` |
| `(0, 0, 255)` | `(0, 20, 255)` |

Nachbarwerte blieben unverändert. Das ist eine diskrete Substitution, keine kontinuierliche Kalibrierung. Als optionales, hardware-spezifisches Weiß-Preset wurde zusätzlich `(155, 255, 140)` beobachtet, das im Test als weiß erschien. Die eigentliche Ursache (LED-Kanalbalance, Controller-Verhalten, Host-Kompensation) blieb nicht abschließend geklärt; die Anwendung behandelt die Korrektur daher als empirisches, optionales E24-Preset und nicht als universelle Farbkalibrierung.

#### Das echte Protokoll: Windows mit physischem USB-Passthrough

Der entscheidende Schritt war, die originale Windows-Software in der VM über USB-Passthrough direkt auf die reale `048d:600b`-Tastatur zugreifen zu lassen und den USB-Verkehr mit `usbmon` mitzuschneiden. Ein rein virtueller FunctionFS-Endpunkt war zuvor gescheitert, weil er nur ein Interface und eine falsche `0x80`-Antwort lieferte – die originale Software erkannte die Tastatur nicht als `MEZone_3p1nd_102`.

Mit echter Hardware zeigte sich das vollständige Wire-Protokoll:

- Feature-Befehle sind exakt 8 Byte; unter Linux-hidraw kommt ein führendes Report-ID-Byte `0x00` hinzu (9 Byte Feature-Puffer, 65 Byte Output-Puffer).
- Probe: `80 00 00 00 00 00 00 00`; Antwort `80 22 03 00 00 00 00 00`.
- Helligkeit: `09 02 BB ...` mit `BB ∈ {0, 8, 22, 36, 50}`.
- Farbe: `14 00 ZZ RR GG BB 00 00`, Slot `ZZ = 1..8`.
- Effekt: `08 02 EE SS BB DD 00 00`; `EE` = Effekt-ID, `SS` = Geschwindigkeit, `BB` = Helligkeit, Byte 5 ein separater Parameter (`0x08`), **Byte 6 die Richtung** (bei Welle `01` rechts, `02` links, `03` oben, `04` unten). Frühere Annahmen, die Richtung liege in Byte 5, waren falsch.
- Commit für normale Effekte: `12 00 03 00 00 00 00 00`, gefolgt von einem 64-Byte-Null-OUT.
- UserMode: `08 02 33 00 BB 00 00 00`, `12 00 00 08 00 00 00 00`, dann 8 × 64 Byte = 512 Byte = 128 Slots × 4 Byte `[00, R, G, B]`.
- Die zwölf Effekte haben eigene IDs: Single `01`, Breathing `02`, Wave `03`, Reactive `04`, Rainbow `05`, Ripple `06`, Marquee `09`, Raindrop `0A`, Aurora `0E`, Gaming `15`, Spark `11`, Music `22` + `33`, dazu UserMode `33`.
- Die logische Zuordnung der 126 Slots: `row = ID // 21`, `col = ID % 21`, `slot = col × 6 + (5 − row)`.
- Physisch bestätigt wurden 116 nicht zusammenhängende Tasten-IDs: 0–101 sowie 14 weitere oberhalb von 101 (`102`, `105`, `107`, `108`, `109`, `112`, `115`, `117`–`123`). Zehn logische IDs (`103`, `104`, `106`, `110`, `111`, `113`, `114`, `116`, `124`, `125`) sind nicht belegt; 126/127 sind Padding.

#### Der Musikmodus und die 32-Byte-Falle

Die Musikfunktion war lange ein Rätsel. Die Linux-Implementierung sendete zunächst auf Verdacht `26 00 LL` mit einem Audiolevel und anschließend ein 64-Byte-Paket aus Nullen. Die Tastatur blieb dunkel.

Die Ursache war eine Mischung aus falscher Interpretation und einem Werkzeugartefakt:

- Die Textausgabe von `usbmon` zeigte nur die ersten 32 Byte eines 64-Byte-Pakets. Dadurch sahen auch die Windows-Pakete wie Nullpakete aus.
- Eine vollständige Binäraufzeichnung zeigte: Windows sendet pro Zeile `26 00 RR` (`RR = 0..5`) gefolgt von einem **nicht-null** 64-Byte-Paket mit planarer Farbkodierung `[Pad, 21 × Blau, 21 × Grün, 21 × Rot]`. 394 von 565 Paketen waren nicht-null; die sichtbaren Bytes lagen ausschließlich in den letzten 21 Positionen.
- Ein exakter Replay der aufgezeichneten Windows-Sequenz auf der realen Linux-Tastatur funktionierte im Test. Die Linux-Binäraufzeichnung stimmte in allen 1.144 Replay-Ereignissen mit den Windows-Daten überein.
- Eine Orientierungsprüfung zeigte: logische Zeile 0 ist die unterste physische Reihe, Zeile 5 die oberste; Spalte 0 links, Spalte 20 rechts.
- Der PipeWire-Pfad scheiterte zusätzlich daran, dass `wpctl inspect` eine Node-ID (46) lieferte, `pw-record` aber den `object.serial` (60) des Default-Sinks brauchte. Nach korrekter Auflösung und einem `stdbuf -o0`/`--latency 20ms`-Aufruf sank die Capture-Wartezeit auf durchschnittlich 0,055 ms; die FFT-Berechnung dauerte im Mittel 0,387 ms (max. 0,52 ms), die Aktualisierungsrate lag bei etwa 43,9 Hz.

Die Linux-Musikvisualisierung ist ausdrücklich eine **eigene Implementierung**, keine Rekonstruktion der Windows-Audioanalyse: ein Sieben-Band-FFT-Spektrum (48 kHz, mono s16, Hann-Fenster, FFT 2048, Hop 1024, 45 Hz Update, Bänder 20–60 bis 8–16 kHz) mit optionalem RMS-Volumenmesser. Der Mikrofon-Fallback ist ausgeschlossen; es wird ausschließlich der Output-Monitor des Standard-Sinks verwendet.

---

## 12. Physische Validierung am XMG FUSION E24

Die folgende Übersicht ordnet die wichtigsten Messreihen nach Domänen. Alle Werte sind auf dem konkreten E24/BIOS-`N.1.07A08`/EC-`1.23`-Stand beobachtet.

### 12.1 Thermische Referenz und Sensorverhalten

Vor der Entwicklung der Sicherheitsmechanismen wurde das thermische Verhalten des Notebooks unter verschiedenen Lastbedingungen untersucht. Dabei standen insbesondere kurzfristige Temperaturspitzen, die Reaktionszeit der Lüfter und Abweichungen zwischen den verfügbaren Sensorquellen im Vordergrund.

| Untersuchung | Messergebnisse |
|---|---|
| Leerlauf | CPU-Package 62–64 °C, GPU 54,2–54,6 °C, RAPL ca. 10–11,5 W, Lüfter ca. 2.600 RPM, PWM-Rohwerte 70/70 |
| Einfacher Busy-Loop (3,5–4,9 % CPU-Gesamtauslastung) | Package-Leistung 31–35 W, einzelne CPU-Kerne erreichten innerhalb der ersten Sekunde 94–97 °C. Die Last wurde rund 20 Sekunden lang aufrechterhalten. Vergleichbares Verhalten unter allen drei Linux-Leistungsprofilen. |
| Thermisches Throttling während 20 Sekunden | Anstieg der Throttling-Zähler um 1.894 bis 2.095 Ereignisse und der Throttling-Zeit um 5,4 bis 6,2 Sekunden. Keine kritischen Temperaturalarme. |
| Reaktionszeit der Lüfter | Erster Anstieg nach 2,68–3,70 Sekunden, 50 % Lüfterleistung nach ca. 11,2–11,7 Sekunden und 90 % nach ca. 18,7–20,2 Sekunden. |
| Abweichungen zwischen Sensoren | Temperaturdifferenzen von vereinzelt bis zu 35 °C zwischen `coretemp` und `x86_pkg_temp` beziehungsweise den thermischen Zonen. Einzelne Temperaturspitzen von 96–99 °C auch bei geringer Leistungsaufnahme. |
| Ressourcenverbrauch der Temperaturüberwachung | Ursprüngliche Überwachung mit wiederholtem Laden und Entladen des Kernelmoduls (`insmod`/`rmmod`): ca. 48 % eines CPU-Kerns. Überarbeitung mit dauerhaft geladenem, ausschließlich lesendem Kernelmodul: 0,6–1,1 %. |

Die Messungen zeigten, dass einzelne CPU-Kerne bereits bei geringer Gesamtauslastung innerhalb kürzester Zeit hohe Temperaturen erreichen können, während die Lüfter mit deutlicher Verzögerung reagieren.

Diese Beobachtungen flossen unmittelbar in die Entwicklung der Sicherheitsmechanismen ein. Die hardwareseitigen Schutzfunktionen und das thermische Throttling bleiben unabhängig von der Softwaresteuerung aktiv. Die zusätzliche Überwachung unterscheidet zwischen kurzfristigen Temperaturschwankungen, anhaltenden Auffälligkeiten und kritischen Zuständen.

Bei den Untersuchungen der Akkuladeprofile wurde das Abfrageintervall der Temperatursensoren später auf 500 Millisekunden verkürzt. Anhaltende Abweichungen zwischen `coretemp` und `x86_pkg_temp` werden als Warnung erfasst. Das Überschreiten festgelegter Temperaturgrenzen oder das Auftreten kritischer Hardwareereignisse führt weiterhin zum Abbruch der jeweiligen Operation.

### 12.2 Fan Boost

| Merkmal | Beobachtung |
|---|---|
| Physischer Knopf (FB1) | WMI-Event `0xD2`; `0x0768 0x00 → 0x04`; `0x0751 0x10 → 0x50`; PWM 90 → 200; Hauptlüfter 3.276 → 5.659 RPM; zweiter Lüfter 3.297 → 5.674 RPM; `0x0767` blieb 0; PL1L/PL2L unverändert |
| Software-FB2a | RMW nur auf `0x0751` Bit 6; Status-Ack ~200 ms; WMI-Event `0xD2`; 5,13 s Haltezeit; danach `0x50 → 0x10`, Status `0x00`, Rückfall auf Automatik mit PWM ~1.865/1.822 RPM im Abklingen |
| Erkenntnis | Der Trigger `0x0767` ist für Software-Fan-Boost nicht nötig; ein Schreiben auf `0x0768` wäre falsch, da es ein Statusbyte ist |
| Produktive Qualifikation (24.12.) | T1 im nativen Automatikmodus bestanden; T2 mit aktiver Custom-Kurve: ein RMW `0x10 → 0x50` erzeugt PWM 200/200 und ~5.600 RPM; zweites RMW zurück zur unveränderten Kurve inklusive Hysterese; Tabelle blieb byte-identisch; Boost-Zyklus = +2 Writes |

Damit ist Fan Boost eine der am klarsten abgegrenzten Funktionen: ein einzelnes Bit, ein reiner Read-Modify-Write, ein nur lesbarer Status – und ein klarer Fall für „niemals Trigger oder Status schreiben“.

### 12.3 Feste und native Fan-Profile

| Experiment | Ergebnis | ECRW-Bilanz |
|---|---|---|
| 100:100 (P2c revised) | Beide Lüfter PWM 200/200, Peak 5.765/5.734 RPM, 120,59 s; Restore-Register verifiziert | 198 (1 Ownership + 1 Split + 96 Tabelle + 1 Enable + 1 Disable + 1 Split + 96 Zero + 1 Release) |
| 80:80 (P2d-2) | PWM 160/160 nach ~35,5 s, Plateau, RPM 4.856–4.889; Turbo während der Prüfung deaktiviert, danach wiederhergestellt | 102 (99 Entry + 3 Restore) |
| 60:80 / 80:60 (P2d-3) | Unabhängige Kanäle; Zielwerte 120/160 bzw. 160/120; CPU-Spalte folgt Hauptlüfter, GPU-Spalte zweitem Lüfter | 102 je Lauf |
| In-place CPU-Updates (P2d-4/5) | 47-Byte-Block, `0x07C6` bleibt aktiv; 60:80 → 80:80 bzw. 80:80 → 60:80; Ziel PWM 160 in 13,56 s bzw. 120 in 13,58 s | 245 je Lauf, nur die geplanten Adressen |
| Fast Reentry (Phase 34B) | Identische retained Tabelle: 3 Entry-Writes + 3 Restore-Writes = 6; kein Tabellenwrite; erster Cooling-Sample nach 1,057 s | 6 |
| Profilwechsel bekannt (Phase 37) | 99-Write-Profilwechsel + 3 Restore; asynchrone Ziele 120/160 in 20,7 s bzw. 33,3 s erreicht | 102 |
| CPU-Hysterese v4 (Phase 39F) | `raw160 ↔ raw180` autonom; Aufwärts bei EC 66 °C, Abwärts bei EC 59 °C; keine zusätzlichen Writes während der Übergänge | 99 + 3 = 102 |

### 12.4 Suspend, Reboot, Shutdown und Hibernate

Neben der regulären Lüftersteuerung wurde auch das Verhalten bei Prozessausfällen, Systemneustarts und unterschiedlichen Energiezuständen untersucht. Entscheidend war dabei, ob die Hardware unabhängig vom Zustand der Anwendung zuverlässig zur automatischen Firmwaresteuerung zurückkehren kann.

#### Ausfall des Systemdienstes

Um einen blockierten Systemdienst zu simulieren, wurde dessen Ausführung mittels `SIGSTOP` unterbrochen. Nach Ablauf der Lease von etwa 15 Sekunden stellte der Kernel-Watchdog selbstständig die automatische Firmwaresteuerung wieder her. Nach Fortsetzung des Dienstes mittels `SIGCONT` wurde der aktuelle Hardwarezustand übernommen, ohne die Wiederherstellungssequenz erneut auszuführen.

Ein erzwungener Prozessabbruch mittels `SIGKILL` bei vorübergehend deaktiviertem automatischem Dienstneustart (`Restart=no`) führte zum selben Ergebnis. Beim anschließenden Start des Dienstes wurde kein Lüfterprofil eigenständig aktiviert.

#### Systemneustart

Nach einem Neustart wurde das Kernelmodul ohne EC-Zugriffe geladen. Der Systemdienst bestätigte den automatischen Betriebszustand ebenfalls ohne Schreibzugriffe.

Die anschließende Aktivierung einer Lüfterkurve aus der vollständig geleerten Tabelle erforderte exakt 99 EC-Schreibzugriffe. Nach der regulären Rückkehr zur Firmwaresteuerung lag der Zähler bei insgesamt 102 Schreibzugriffen.

Die zuvor erhaltene Lüftertabelle war nach dem Neustart nicht mehr vorhanden. Stattdessen wurde die erwartete Zero-Table vorgefunden.

#### Vollständiges Herunterfahren

Nach dem Herunterfahren mittels `systemctl poweroff` und anschließendem manuellen Einschalten ergab sich dieselbe Bilanz der Schreibzugriffe.

Bei der Beobachtung des Kühlungsverhaltens zeigte sich jedoch ein weiterer Effekt: Der zweite Lüfter blieb vorübergehend stehen. Die PWM-Steuerung wurde nach 87,72 Sekunden wieder aktiviert, während die tatsächliche Drehbewegung nach 88,757 Sekunden einsetzte. Bei der vorherigen Untersuchung nach einem Neustart war die Drehbewegung bereits nach 10,487 Sekunden wieder aufgenommen worden.

Die Ursache für diesen deutlichen zeitlichen Unterschied konnte nicht abschließend geklärt werden. Die Beobachtung wurde deshalb getrennt von den Ergebnissen der eigentlichen Lüftersteuerung dokumentiert.

#### Suspend und Resume

Insgesamt wurden fünf erfolgreiche Suspend-/Resume-Zyklen mit unterschiedlichen Konfigurationen durchgeführt. Dazu gehörten Tests mit aktivierter und deaktivierter automatischer Profilwiederherstellung, der regulären Firmwaresteuerung sowie wiederholten Schlafzyklen.

Nach Resume zeigte sich eine eigenständige Änderung durch die Firmware: Das Register `0x07C5` nahm den Wert `0x28` an, wobei Bit 3 gesetzt war.

Die Implementierung berücksichtigt deshalb sowohl `0x20` als auch `0x28` als zulässige Ausgangszustände. Beim Aktivieren und Deaktivieren des Split-Modus wird ausschließlich Bit 7 mittels Read-Modify-Write verändert (`0x28 ↔ 0xA8`). Das von der Firmware gesetzte Bit 3 bleibt erhalten.

Die abschließenden Schreibzähler stimmten mit jeweils 174 Schreibzugriffen überein.

#### Hibernate (ACPI S4)

Für die Untersuchung des Ruhezustands wurde eine dedizierte Swap-Datei (`/swap.hibernate`) mit 48 GiB auf dem Root-Dateisystem eingerichtet. Dazu wurden `/etc/fstab` und die Dracut-Konfiguration für Resume ergänzt sowie die Initramfs neu erstellt. Die bereits vorhandene Swap-Datei `/swap.img` mit 8 GiB blieb unverändert.

Vier vollständige S4-Zyklen wurden erfolgreich durchgeführt.

Anders als bei Suspend setzte die Firmware nach dem vollständigen Abschalten im S4-Zustand die EC-Lüftertabelle auf die Zero-Table und das Register `0x07C5` auf `0x20` zurück.

Für die automatische Wiederherstellung einer Lüfterkurve nach Hibernate wurde daher eine verzögerte Aktivierung untersucht. Diese wartet auf eine thermische Stabilisierung des Systems:

| Messquelle | Temperaturschwelle |
|---|---:|
| EC-Temperatur | unter 65 °C |
| Mutmaßlicher GPU-Temperaturwert des EC | unter 75 °C |
| Host-Temperatur | unter 80 °C |
| Maximale Wartezeit | 120 Sekunden |

Feste Lüfterleistungsprofile werden bei einer vollständig geleerten Tabelle nicht aktiviert. Native Lüfterkurven werden dagegen über die vollständige Aktivierungssequenz mit 99 Schreibzugriffen wiederhergestellt.

Im letzten S4-Zyklus stieg die EC-Temperatur nach der erneuten Aktivierung kurzzeitig auf 72 °C. Der zu diesem Zeitpunkt verwendete thermische Schutzmechanismus reagierte mit drei Schreibzugriffen, stellte die automatische Firmwaresteuerung wieder her und meldete den Sicherheitszustand `fault_safe`. Die anschließende explizite Wiederherstellung verlief erfolgreich.

Die abschließenden Schreibzähler stimmten mit jeweils 588 Schreibzugriffen überein.

#### Erkenntnisse aus den Schlafzyklen

Während der ersten Untersuchungen traten nach dem Aufwachen kurzzeitige EC-Temperaturspitzen zwischen 70 und 80 °C auf. Diese verhinderten erwartungsgemäß eine sofortige Wiederanwendung der Lüfterkurve.

Darüber hinaus wurden Fehler in der Koordination zwischen den Sleep-Hooks und der verzögerten Profilwiederherstellung festgestellt. Unter bestimmten Bedingungen wurde ein geplanter Wiederherstellungsversuch durch einen Sleep-Hook ohne weitere Aktion gelöscht. In einem anderen Fall blieb ein veralteter Wiederherstellungsauftrag bestehen.

Die entsprechenden Abläufe wurden korrigiert und anschließend erneut am realen Gerät überprüft.

Die Untersuchungen verdeutlichten, dass Suspend und Hibernate nicht als identische Systemübergänge behandelt werden können. Während bei Suspend bestimmte Registerzustände erhalten bleiben oder durch die Firmware verändert werden, kann Hibernate zu einer vollständigen Neuinitialisierung der EC-Lüftertabelle führen. Die Wiederherstellungslogik muss deshalb stets den tatsächlich vorgefundenen Hardwarezustand berücksichtigen.

### 12.5 Validierung der Tastaturbeleuchtung

Nach der Rekonstruktion des HID-Protokolls wurden die einzelnen Funktionen der Tastaturbeleuchtung am realen Gerät überprüft.

- **Helligkeit:** Alle fünf Helligkeitsstufen (0/8/22/36/50) wurden durch HID-Schreib- und Lesezugriffe bestätigt. Der zuvor ermittelte Ausgangswert von 36 konnte nach Abschluss der Tests wiederhergestellt werden.

- **Beleuchtungseffekte:** Sämtliche zwölf Effekt-IDs sowie der UserMode wurden anhand der Windows-USB-Mitschnitte rekonstruiert und anschließend mit der nativen Linux-Implementierung am Notebook getestet.

- **Individuelle Tastenbeleuchtung:** Die ermittelten 116 Tasten-IDs wurden manuell den entsprechenden Tastenbezeichnungen zugeordnet. Die grafische Anwendung verwendet ein deutsches ISO-Referenzlayout mit 102 Tasten. Die logische Slot-Struktur des Controllers wurde ebenfalls untersucht.

- **Musikvisualisierung:** Das Zeilenprotokoll wurde durch die vollständige Wiedergabe aufgezeichneter HID-Sequenzen sowie gezielte Farb-, Zeilen- und Spaltentests überprüft. Sowohl die eigenständig entwickelte FFT-basierte Musikvisualisierung als auch die alternative RMS-Pegelanzeige wurden erfolgreich am Notebook getestet.

- **Speicherung der Beleuchtungseinstellungen:** Die Linux-Anwendung speichert Beleuchtungsprofile lokal im JSON-Format. Schreibzugriffe auf den NVRAM des Controllers finden nicht statt. Die über die Windows-Anwendung angebotene dauerhafte Speicherung wurde bewusst nicht an der realen Hardware getestet und wird von der Linux-Implementierung nicht unterstützt.

- **Integration in die Anwendung:** Bei den ersten Tests der vollständigen Anwendung wurden unter anderem der statische Beleuchtungseffekt `Single` mit dem Farbwert `#3366FF` sowie die individuelle Beleuchtung der 102 zugeordneten Tasten erfolgreich überprüft. Die Audioverarbeitung wird erst bei ausdrücklicher Aktivierung der Musikvisualisierung gestartet.

### 12.6 Batterieprofile: Was am Ende bleibt

Die vollständigen Kurven (High, Balanced, Eco) wurden bereits in Kapitel 11.1 beschrieben. Zusammenfassend:

- Die Profilbits werden unter Ownership akzeptiert, gehalten und per Readback bestätigt.
- Nach Freigabe der Ownership wechselt zurück die Firmware innerhalb von etwa 2 s auf High Capacity.
- Alle drei Profile zeigten denselben Ladeverlauf bis 100 %: Vollladung unter 80 %, Stromschritt bei 80 %, Taper, `Full`, 6,4 Ah, 0 Zyklen, kein Alert.
- Profilunterschied nur beim Reststrom bei `Full`: Balanced/Eco ~306–340 mA, High 0 mA; die Firmware-Algorithmik dahinter ist unbekannt.
- Eine prozentuale Ladegrenze ist nicht verfügbar; `0x07B9` bleibt blockiert, `0x07D0` verboten, `0x04A2` nur Rohwert.

Das ist ernüchternd im Hinblick auf das ursprüngliche Ziel – aber wissenschaftlich sauber und für die Produktgestaltung entscheidend.

---

## 13. Entwicklung einer sicheren Hardwaresteuerung

### 13.1 Warum eine reine Userspace-Lösung nicht genügt

Die EC-Schnittstelle ist attraktiv einfach: `ECRR(addr)` und `ECRW(addr, value)` sind nur zwei ACPI-Methoden. Genau diese Einfachheit ist aber auch das Risiko:

- Die AML prüft die Adresse nicht.
- Ein falscher Offset kann in einem benachbarten EC-Bereich landen.
- Ein unvollständiger Tabellenwrite bei aktivem Custom-Control kann die Lüfterregelung in einen undefinierten Zustand bringen.
- Fällt der steuernde Userspace-Prozess aus, muss die Firmware oder der Kernel unabhängig in einen sicheren Zustand zurückkehren.
- Ein Thermalabbruch darf nicht von der Reaktionsfähigkeit eines GUI-Prozesses abhängen.

Die Architektur trennt deshalb strikt:

1. **Policy und Benutzerinteraktion:** unprivilegierte GUI, explizite Einwilligung, Darstellung von gewähltem vs. angewendetem Zustand.
2. **Berechtigter schmaler Helper:** Allowlist-Kommandos, kein generischer EC-/HID-Rohzugriff, kein Shell-Aufruf.
3. **Dienst:** verwaltet Sessions, Profile, Persistenz und Heartbeats.
4. **Kernelmodule:** einzige Instanz mit EC-Schreibzugriff; prüfen Fingerprint, Allowlist, Zustandsmaschine und Readback; enthalten den unabhängigen Watchdog.
5. **Firmware:** bleibt die Autorität für Temperaturregelung, Ladepolicy und Hardware-Schutz.

### 13.2 Der sichere Schreibzyklus

```mermaid
sequenceDiagram
    participant U as Benutzer
    participant S as Fan-Service
    participant K as xmg_fan_lifecycle.ko
    participant EC as Embedded Controller

    U->>S: Profil anwenden (explizit)
    S->>K: arm / activate / Lease-Token
    K->>EC: ECRR(0x0741) frisch lesen
    K->>EC: ECRW(0x0741): nur Bit 0 setzen
    Note over K: Lease + Watchdog aktiv<br/>unabhängig von Userspace
    K->>EC: 0x07C5 Split setzen (nur Bit 7, RMW)
    K->>EC: 96 Tabellenbytes schreiben<br/>während 0x07C6 = 0x00
    K->>EC: Readback + Vergleich mit Solltabelle
    K->>EC: ECRW(0x07C6, 0x04) Enable zuletzt
    loop Heartbeat
        S->>K: Lease erneuern
    end
    alt reguläres Restore oder Timeout / Fehler / Thermal
        K->>EC: 0x07C6 = 0x00 (Custom aus)
        K->>EC: 0x07C5: nur Bit 7 zurücknehmen
        K->>EC: Zero-Table oder retained Tabelle verifizieren
        K->>EC: 0x0741: nur Bit 0 löschen (Ownership zuletzt)
    end
```

Die Reihenfolge ist sicherheitskritisch:

- **Beim Aktivieren:** Ownership → Split → vollständige Tabelle (bei deaktiviertem Custom-Control) → Readback → Enable zuletzt. Niemals eine unvollständige Tabelle aktivieren.
- **Beim Deaktivieren:** Custom-Control zuerst aus; dann Split und Tabelle; Ownership zuletzt freigeben. So kann kein Zwischenzustand entstehen, in dem eine aktive Custom-Regel auf eine halb geschriebene Tabelle zeigt.
- **Bei Retention:** Bekannte Tabellen können nach einem regulären Restore im EC verbleiben. Ein erneutes Aktivieren derselben Tabelle kostet dann nur 3 Control-Writes (Fast Reentry). Ein Wechsel von einer bekannten auf eine andere bekannte Tabelle kostet 99 Writes; eine Zero-Table-Einführung ebenfalls 99 Writes.
- **Bei unbekannten Tabellen:** Fail-closed. Keine Aktivierung, kein Blind-Restore unbekannter Zustände.

### 13.3 Unabhängigkeit von Watchdog und Recovery

Der Kernel-Watchdog ist nicht an den Userspace-Prozess, an einen Heartbeat-Thread oder an einen GUI-Status gebunden. Nach der Aktivierung läuft ein `delayed_work`-Timer mit einer endlichen Lease (typischerweise 5–30 s, Standard 15 s). Bleibt die Erneuerung aus, läuft die Wiederherstellung im Kernel ab:

- Custom-Control aus,
- Split bitselektiv zurück,
- Tabelle auf den bekannten/Zero-Zustand verifizieren oder wiederherstellen,
- Ownership zuletzt freigeben,
- Modulreferenz erst nach verifizierter Freigabe und sicherem Zustand loslassen.

Bei unklaren Hardwareantworten wird die Referenz gehalten und ein expliziter Review-/Fault-Zustand gemeldet. Ein `rmmod` wird über eine Selbstreferenz blockiert, solange der Modulzustand nicht sicher ist. Es gibt keinen stillen Forced-Unload und keine automatische Wiederholung nach unklaren Schreibfehlern.

### 13.4 Temperatur- und Kühlungsschutz

Die Sicherheitsgrenzen sind mehrschichtig und wurden bewusst konservativ gehalten:

- **Kernel-/EC-Ebene:** EC-Temperatur-Grenzen, GPU-Kandidat, PWM-/RPM-Plausibilität, Stall-Erkennung (`PWM > 0` und `RPM < 300` über drei Samples), Readback-/Ownership-Prüfungen.
- **Host-Ebene:** `coretemp` und Thermalzonen mit sofortigem Hard-Limit 95 °C, Warnung 80 °C mit Bestätigung; Kernel-EC-Hard-Limit 70 °C, Warnung 65 °C, GPU-Kandidat-Warnung 75 °C.
- **Kühlungsbeobachtung nach Restore:** 1-s-Samples bis maximal 120 s; ein transienter sekundärer Stillstand mit autonomer Wiederaufnahme wird von einem kommandierten Stall unterschieden.
- **Temporäre Thermo-Rückkehr (Produktversion 2.0.0-15/16):** Bei einem reinen Temperaturereignis mit nachweislich gesunder Hardwaresteuerung wird sofort auf Firmware-Automatik zurückgeschaltet (3 Writes), das Profilziel bleibt erhalten. Eine Rückkehr erfolgt nur nach durchgehend ≤ 78 °C für 30 s. Bei einem zweiten kritischen Ereignis oder Fehler folgt der dauerhafte Fallback auf Firmware-Automatik. Der Mechanismus wurde mit kontrolliert injizierter Thermalbeobachtung und realen Kernel-/EC-Pfaden qualifiziert.

### 13.5 Beispiele für Sicherheitsfehler, die behoben wurden

Die Sicherheitsarchitektur war nicht von Anfang an perfekt. Im Verlauf der Entwicklung mussten mehrere Fehler behoben werden:

- **B3-Wiederherstellung:** Nicht initialisierte Restore-Flags verhinderten im ersten Abbruch die automatische Rückgabe; Fix mit Tests.
- **P2a-Loader:** NULL-`uargs` bei `finit_module` führte zu `EFAULT`; Fix: immer gültiger NUL-terminierter Puffer, explizite `ctypes`-Typen, Architektur-Syscallnummer, Fehlerarchivierung.
- **Sysfs-Short-Write:** Parser kürzte den Rückgabewert; Fix: Original-`count` bleibt erhalten, Parser arbeitet auf einer Kopie.
- **FB2a `expected_status`:** Ein `bool`-Typ wurde zu `0x01` statt `0x04`; die Aktivierung lief kurz an, der Watchdog rollte sicher zurück. Fix: `u8`, Polling der Readback-Antwort, zustandsbasierte Recovery ohne Blind-Write.
- **Race im Sleep-Hook:** Ein verspäteter `suspend_cancel`-Noop löschte einen geplanten Retry; Fix: Noop erhält den Pending-Retry, echte Cancellation löscht ihn.
- **Batterie-Sensor-Policy:** Zu grobes 4-s-Raster mit Persistenz über Lücken löste Abbrüche durch kurze Coretemp-/Zonen-Diskrepanzen aus. Fix: 0,5-s-Auswertung, Gap-Begrenzung 1,25 s, Diskordanz als Warnung; absolute Grenzen bleiben fail-closed. Eine echte 100-°C-Grenzwertverletzung brach weiterhin korrekt ab.
- **Policy-Study-Guard:** Ein Prüfskript hielt `0x0741 = 0x04` fälschlich für aktive Ownership, obwohl `0x04` ein akzeptierter inaktiver Zustand ist. Der Lauf stoppte nach einem Sample; die Korrektur wurde offline getestet. Der Fehlversuch lieferte keine neuen wissenschaftlichen Daten und wurde als solcher dokumentiert.

---

## 14. Von den Forschungsprototypen zu eigenen Linux-Kernelmodulen

### 14.1 Die Forschungsmodule

Die ersten Module waren absichtlich klein und spezialisiert:

- **`xmg_probe`** für T2: genau ein `ECRR(0x0740)`, sonst nichts.
- **`xmg_probe_t3`** und Fan-/F2-Varianten: feste Allowlisten einzelner Register, ein Lesevorgang pro Modulload, exakte DMI-/BIOS-/EC-Prüfung, keine Schreibpfade.
- **`xmg_ec_telemetry`**: ein persistentes Read-only-Modul mit 34 festen Adressen, Mutex, 6-ms-Abstand zwischen Reads, Rate-Limit von 1 s, `trylock` und root-only-Snapshot (0400). Es lieferte reproduzierbare Snapshots mit mittlerer Latenz ~231–235 ms bei minimalem CPU-Overhead und ersetzte das teure Laden/Entladen für jede Messung.
- **`xmg_ownership_recovery`**: Ownership-Zustandsmaschine mit `arm`/`activate`/`trigger`/`disarm`, Kernel-Watchdog, Readback-Polling, One-Shot-Wiederherstellung und Selbstreferenzschutz.
- **Batterie-Module** für B3 (`0x07B9`), P1 (`0x07A6`) und Phase 40 (`0x0741` + `0x07A6`), jeweils mit festen Kommandos und Recovery.
- **Fan-Retained-Kandidat** für die Erkundung von Retained-Table, Fast-Reentry, Zero-Table-Eintrag und später die produktive `xmg_fan_lifecycle`-Linie.

Diese Module waren keine „kleinen Tools für zwischendurch“: Aus ihnen wurden die Sicherheitsmechanismen, die ins Produkt übergingen.



### 14.2 Das Kernelmodul für die Lüftersteuerung

Das Kernelmodul `xmg_fan_lifecycle.ko` führt beim Laden keine EC-Zugriffe durch. Zunächst werden lediglich die erforderlichen DMI-, ACPI- und Sysfs-Schnittstellen geprüft. Eine automatische Übernahme der Hardwaresteuerung findet nicht statt. Ebenso existieren keine Modulparameter, über die beliebige EC-Register angesprochen werden können.

Die Implementierung beschränkt sich auf einen definierten Funktionsumfang:

- **Zulässige Lüfterprofile:** Das Modul verwendet eine explizite Allowlist bekannter Profile. Dazu gehören die festen Lüfterleistungsprofile `fixed_60_80`, `fixed_80_60`, `fixed_80_80` und `fixed_100_100`, die diagnostischen Lüfterkurven `diagnostic_xmg_v2`, `v3` und `v4_cpu64_60`, die benutzerdefinierte Lüfterkurve `custom_lcc_curve` sowie die vollständig geleerte Lüftertabelle (Zero-Table).

- **Prüfung des Ausgangszustands:** Vor der Übernahme der Lüftersteuerung überprüft `verify_automatic` den aktuellen Hardwarezustand. Erwartet werden eine aktive automatische Firmwaresteuerung, eine bekannte oder vollständig geleerte Lüftertabelle, ein Split-Zustand von `0x20` oder `0x28`, ein Custom-Zustand von `0x00`, inaktive Ownership und gültige Telemetriedaten.

- **Kontrollierte Aktivierung:** Die Übernahme erfolgt über ein Lease-Token und eine explizite Aktivierungsfreigabe (`arm`). Nach der Validierung des Ausgangszustands wird die vorgesehene Schreibsequenz ausgeführt. Die geschriebenen Werte werden anschließend zurückgelesen und der resultierende Hardwarezustand erneut geprüft.

- **Unterschiedliche Aktivierungspfade:** Abhängig vom vorhandenen Hardwarezustand unterscheidet das Modul zwischen einer erneuten Aktivierung einer bereits vorhandenen Lüftertabelle, einem Profilwechsel und der Initialisierung aus einer vollständig geleerten Tabelle. Die erneute Aktivierung benötigt lediglich drei EC-Schreibzugriffe, während ein Profilwechsel oder die Initialisierung 99 Schreibzugriffe erfordert.

- **Wiederherstellung der Firmwaresteuerung:** Für die reguläre Rückkehr zur automatischen Lüftersteuerung genügen drei Schreibzugriffe auf die Steuerregister. Die Lüftertabelle selbst muss dabei nicht verändert werden. Ein unabhängiger Watchdog im Kernel überwacht den Zustand auch dann, wenn die Anwendung oder der zuständige Systemdienst ausfällt.

- **Systemübergänge:** Ein Power-Management-Notifier behandelt Suspend, Hibernate und Resume. Vor dem Übergang in einen Schlafzustand wird geprüft, ob sich die Hardware in einem dafür geeigneten Zustand befindet.

- **Fehlerbehandlung:** Bei unerwarteten Hardwarezuständen wechselt das Modul in den Sicherheitszustand `fault_safe`. Die Rückkehr zum regulären Betrieb erfolgt über eine explizite Wiederherstellungssequenz. Fehlerzustände werden nicht ohne vorherige Prüfung zurückgesetzt.

- **Zugriffsbeschränkung:** Die Statusinformationen werden über eine ausschließlich lesbare Sysfs-Schnittstelle bereitgestellt. Schreibende Zugriffe auf die Kontrollschnittstelle sind Root vorbehalten.

Die eigentliche temperaturabhängige Lüfterregelung verbleibt auch bei benutzerdefinierten Lüfterkurven vollständig in der Firmware. Das Kernelmodul übernimmt die kontrollierte Konfiguration, Zustandsüberwachung und Wiederherstellung, nicht jedoch die kontinuierliche Berechnung der Lüfterleistung.


### 14.3 Das Kernelmodul für die Akkuladeprofile

Das Kernelmodul `xmg_battery_lifecycle.ko` folgt denselben Sicherheitsprinzipien wie das Lüftermodul, beschränkt seine Schreibzugriffe jedoch auf zwei EC-Register:

1. `0x0741`, Bit 0: Übernahme und Freigabe der Ownership.
2. `0x07A6`, Bits 5:4: Auswahl des Ladeprofils mittels Read-Modify-Write und der Maske `0xCF`. Sämtliche übrigen Bits, einschließlich Bit 0 und Bit 3, bleiben dabei erhalten.

Zusätzlich werden bei jeder Prüfung die Register `0x07B9`, `0x07D0`, `0x0704/0x0705` und `0x0494` kontrolliert. Ihre Werte müssen den erwarteten Zustand `0` aufweisen. Schreibzugriffe auf Register der Lüftersteuerung, PWM-Werte oder Lüftertabellen sind nicht Bestandteil des Batteriemoduls.

Eine Besonderheit der Firmware zeigte sich bei der Freigabe der Ownership: Nach etwa zwei Sekunden kehrt das Ladeprofil selbstständig zu High Capacity zurück. Um Balanced oder Eco dauerhaft aktiv zu halten, muss die Ownership daher aufrechterhalten werden.

Für die Verwaltung dieser Zustände verwendet das Kernelmodul eine eigene Zustandsmaschine:

| Zustand | Bedeutung |
|---|---|
| `IDLE` | High Capacity ist aktiv, die Ownership ist freigegeben. |
| `HOLD_ACTIVE` | Das gewählte Akkuladeprofil wird gehalten, während die Lüfter weiterhin durch die Firmware gesteuert werden. |
| `FOREIGN_ACTIVE` | Die Ownership wird durch die benutzerdefinierte Lüftersteuerung gehalten. Änderungen des Akkuladeprofils erfolgen koordiniert mittels Read-Modify-Write. |
| `SUSPENDED_HOLD` | Die Ownership wurde für einen Schlafzustand oder Systemübergang freigegeben. Das gewünschte Ladeprofil bleibt für eine mögliche Wiederherstellung vorgemerkt. |
| `FAIL_CLOSED` | Ein unerwarteter Zustand verhindert weitere reguläre Schreibzugriffe. Die Rückkehr zum normalen Betrieb erfordert eine explizite Wiederherstellung. |

Das Zusammenspiel zwischen Batterie- und Lüftermodul wurde am realen Gerät unter verschiedenen Betriebsbedingungen untersucht. Dazu gehörten der gleichzeitige Betrieb einer benutzerdefinierten Lüfterkurve und eines Akkuladeprofils, Profilwechsel in beide Richtungen sowie die Wiederherstellung des Batterie-Holds nach der Rückkehr zur automatischen Lüftersteuerung.

Weitere Tests umfassten Dienstneustarts, erzwungene Prozessabbrüche mittels `SIGKILL`, das Trennen und Wiederanschließen des Netzteils, Suspend mit erneuter Anwendung des Ladeprofils, Hibernate ohne erneute Anwendung sowie Systemneustarts mit ausdrücklich aktivierter Profilwiederherstellung.

Auch das Verhalten bei thermischen Fehlerzuständen des Lüftermoduls wurde berücksichtigt. In diesem Fall wechselt die Steuerung zunächst in den Sicherheitszustand `fault_safe`. Nach der Freigabe des Fehlerzustands (`fault-release`) stellt der Systemdienst im Rahmen seiner Zustandsüberwachung das gewünschte Akkuladeprofil wieder her und führt das Batteriemodul zurück in den Zustand `HOLD_ACTIVE`.


### 14.4 Paketierung und Systemintegration

Die Kernelmodule werden über DKMS gegen die Kernel-Header des jeweiligen Systems kompiliert. Dadurch können sie auch bei Kernelaktualisierungen neu gebaut werden. Die Installation der Anwendung und ihrer Systemkomponenten erfolgt über ein Debian-Paket.

Bei der Paketierung wurde neben der eigentlichen Installation auch der gesamte Lebenszyklus der Anwendung berücksichtigt:

- Bereits vorhandene, manuell installierte Kernelmodule oder Systemdienste werden auf mögliche Konflikte geprüft. Bei Konflikten wird die Installation abgebrochen.
- Die Kernelmodule werden über `modules-load.d` vor dem Start des zuständigen Systemdienstes geladen.
- Der Systemdienst wird durch `ProtectSystem=strict` eingeschränkt. Schreibzugriffe auf den benötigten Sysfs-Kontrollpfad werden gezielt über `ReadWritePaths` ermöglicht.
- Separate System-Hooks behandeln Suspend und Hibernate sowie die anschließende Wiederherstellung der Hardwaresteuerung.
- Vor einer Aktualisierung oder Deinstallation wird geprüft, ob sich die Hardware in einem sicheren Zustand befindet. Bei der Entfernung werden ausschließlich die von LCC eingerichteten Hibernate-Konfigurationen zurückgenommen.
- Die Versionsangaben in Cargo, Debian-Changelog, Paketierung, DKMS und Update Center werden auf Übereinstimmung geprüft.

Bei den Aktualisierungstests zeigte sich zudem ein Problem im Umgang mit beschädigten DKMS-Registrierungen. Eine verwaiste Registrierung im Format `version: broken` führte dazu, dass `dkms remove` mit den Exit-Codes 3 beziehungsweise 4 abbrach.

Die Paketierungslogik wurde daraufhin erweitert, um sowohl reguläre als auch beschädigte Registrierungseinträge zu erkennen. Verwaiste Einträge werden erst nach eindeutiger Zuordnung zum eigenen Paket und Überprüfung der Version entfernt. Fremde DKMS-Registrierungen bleiben unangetastet.

---

## 15. Entstehung des Linux Control Centers

### 15.1 Vom Oberflächenprototyp zur nativen Hardwaresteuerung

Die Entwicklung der grafischen Anwendung begann mit einem eigenständigen Prototyp in Rust. Ziel war es, die Benutzeroberfläche und ihre Bedienkonzepte zunächst unabhängig von der Hardwareanbindung zu entwickeln.

Bereits dieser Prototyp umfasste acht Bereiche: Übersicht, Kühlung, Tastaturbeleuchtung, Akkugesundheit, Leistung, Profile, Einstellungen und Diagnose. Dazu gehörten ein interaktiver Lüfterkurveneditor, eine grafische Tastaturvorschau, die Darstellung von Akkudaten sowie eine deutsche und englische Benutzeroberfläche.

Als Grundlage für die grafische Oberfläche dienen GPUI 0.3.0 und gpui_platform 0.3.0. Die Anwendung verzichtet vollständig auf Electron, WebView und webbasierte Oberflächentechnologien wie HTML und JavaScript.

Nach der Entwicklung der Benutzeroberfläche wurden die zuvor untersuchten und erprobten Hardwareschnittstellen schrittweise integriert.

Dabei standen insbesondere folgende Aspekte im Vordergrund:

- **Trennung von Benutzeroberfläche und Hardwaresteuerung:** Die grafische Anwendung läuft ohne Root-Rechte. Privilegierte Hardwareaktionen werden über einen Helper mit fest definiertem Befehlsumfang an den zuständigen Systemdienst beziehungsweise das geschützte RGB-Backend weitergeleitet.

- **Reale Hardwaredaten:** Die Telemetrie stammt aus den verfügbaren Linux- und Hardwareschnittstellen. Dazu gehören DMI-, BIOS- und EC-Informationen, CPU- und GPU-Temperaturen, Auslastung, Taktfrequenzen, Package-Leistung, Lüfterdrehzahlen und PWM-Werte. Akkudaten werden über `power_supply`, der CPU-Turbo-Status über `intel_pstate/no_turbo` und die Verfügbarkeit der Tastaturbeleuchtung über die HID-Geräteerkennung ermittelt.

- **Umgang mit fehlenden Messwerten:** Nicht verfügbare Daten werden als solche dargestellt und weder durch Nullwerte noch durch simulierte Messwerte ersetzt. Während einer laufenden Aktualisierung bleibt der zuletzt erfasste Datensatz sichtbar.

- **Freigabe der Hardwaresteuerung:** Vor dem ersten aktiven Hardwarezugriff wird der Benutzer über die damit verbundenen Eingriffe informiert. Die Zustimmung ist an die jeweilige Version der Freigabebedingungen gebunden. Nach der Bestätigung werden die Voraussetzungen für den angeforderten Hardwarezugriff erneut geprüft, bevor die ursprüngliche Aktion ausgeführt wird.

Die folgende Darstellung zeigt die Kommunikationswege zwischen der Benutzeroberfläche, den privilegierten Komponenten und der Hardware.

```mermaid
flowchart LR
    GUI["lcc<br/>Rust/GPUI, unprivilegiert"] -->|"pkexec / polkit<br/>Allowlist"| HELPER["lcc-helper.py<br/>root, definierter Befehlsumfang"]
    HELPER -->|"Unix-Socket"| SVC["xmg-fan-lifecycle.service<br/>Koordination der Hardwaresteuerung"]
    SVC --> FAN["xmg_fan_lifecycle.ko"]
    SVC --> BAT["xmg_battery_lifecycle.ko"]
    FAN -->|"ECRR/ECRW Allowlist"| EC["EC / ACPI INOU0000"]
    BAT -->|"ECRR/ECRW Allowlist"| EC
    HELPER -->|"Geschütztes Backend"| RGB["RGB-Backend<br/>ITE HID 048d:600b"]
    RGB --> HID["/dev/hidraw"]
    GUI -.->|"Lesender Zugriff"| SYS["/sys/kernel/.../status<br/>power_supply, hwmon, intel_pstate"]
```

Durch diese Aufteilung bleibt die grafische Anwendung von der eigentlichen Hardwaresteuerung getrennt. Die Verantwortung für EC-Zugriffe, Zustandsübergänge und die sichere Rückkehr zur Firmwaresteuerung liegt bei den dafür vorgesehenen Systemdiensten und Kernelmodulen.

### 15.2 Funktionsumfang der Anwendung

Die Ergebnisse der Forschungsarbeit flossen in den Linux Control Center for XMG (LCC) ein. Die Version **5.1.16** wird unter dem Paketnamen `linux-control-center-xmg` bereitgestellt und steht unter der Lizenz GPL-2.0-or-later.

Die Anwendung umfasst folgende Funktionen:

- **Übersicht:** Darstellung der Geräteinformationen, CPU- und GPU-Temperaturen, Lüfterdrehzahlen, Akkudaten und Systemauslastung sowie Live-Diagramme zur Beobachtung des Hardwareverhaltens.

- **Kühlung:** Automatische Firmwaresteuerung, native benutzerdefinierte Lüfterkurven, vordefinierte Lüfterprofile, grafischer Lüfterkurveneditor und Fan Boost. Gespeicherte Einstellungen und der tatsächliche Hardwarezustand werden getrennt dargestellt. Die automatische Firmwaresteuerung kann jederzeit wiederhergestellt werden.

- **Tastaturbeleuchtung:** Interaktive Darstellung des deutschen ISO-Tastaturlayouts mit 102 Tasten, zwölf Beleuchtungseffekte, individuelle Tastenbeleuchtung, Anpassung von Helligkeit, Geschwindigkeit und Effektrichtung sowie Musikvisualisierung mittels FFT-Spektrum oder RMS-Pegelanzeige. Hinzu kommen Beleuchtungsprofile, JSON-Import und -Export sowie eine automatische Abschaltung bei Inaktivität mit Überblendung und Wiederaktivierung bei Benutzereingaben. Die Musikvisualisierung verwendet die Audioausgabe des Systems.

- **Akkugesundheit:** Steuerung der nativen Ladeprofile High Capacity, Balanced und Eco sowie Anzeige des Akkuzustands anhand des Verhältnisses zwischen aktueller maximaler Ladekapazität (`charge_full`) und ursprünglicher Designkapazität (`charge_full_design`). Eine frei wählbare prozentuale Ladegrenze wird nicht unterstützt.

- **Leistung:** Anzeige der CPU-Telemetrie sowie Aktivierung und Deaktivierung des CPU-Turbos über die native Linux-Schnittstelle `no_turbo`.

- **Profile:** Erstellen, Bearbeiten, Löschen, Speichern und Anwenden benutzerdefinierter Profile.

- **Einstellungen:** Deutsche und englische Benutzeroberfläche, Auswahl der Temperatureinheit, Autostart, Tray-Einstellungen, Wiederherstellung von Hardwareprofilen nach Systemereignissen, optionale Hibernate-Einrichtung und Verwaltung der Berechtigungen für Hardwarezugriffe.

- **Diagnose:** Anzeige der Hardware- und Firmwareidentität, des aktuellen Systemzustands und der verfügbaren Hardwarefunktionen. Diagnoseinformationen und Protokolle können im JSON-Format exportiert werden.

- **System-Tray:** Native Integration über StatusNotifierItem und DBusMenu mit Anzeige des Lüfter- und Ladeprofils, direkter Steuerung von Fan Boost sowie Aktionen für Suspend und Hibernate. Die Integration unterstützt GNOME AppIndicator einschließlich der Aktualisierung bestehender Menüeinträge über `ItemsPropertiesUpdated`.

- **Update Center:** Automatische Prüfung auf neue Versionen beim Anwendungsstart und anschließend alle zwölf Stunden. Eine manuelle Prüfung ist ebenfalls möglich. Die Funktion dient ausschließlich der Information über verfügbare Aktualisierungen; die Installation bleibt dem Paketmanager überlassen.

- **Hibernate:** Optionale Einrichtung einer dedizierten Swap-Datei (`/swap.hibernate`) einschließlich der erforderlichen fstab- und Dracut-Konfiguration. Die Einrichtung kann vollständig rückgängig gemacht werden, ohne bestehende Swap-Dateien wie `/swap.img` oder fremde Systemkonfigurationen zu verändern. Änderungen erfolgen ausschließlich auf ausdrückliche Anforderung des Benutzers.



### 15.3 Erkenntnisse aus der Systemintegration

Mit der Integration der einzelnen Hardwarefunktionen in eine gemeinsame Anwendung traten weitere Probleme auf. Diese betrafen weniger die rekonstruierten Hardwareprotokolle selbst als vielmehr das Zusammenspiel zwischen Firmware, Kernelmodulen, Systemdiensten und Benutzeroberfläche.

- **Aktivierung der Lüftersteuerung:** Bei einem frühen Integrationstest konnte die Aktivierung durch das Kernelmodul nicht bestätigt werden (`kernel_activation_not_verified`). Der Dienst kehrte automatisch zur Firmwaresteuerung zurück, ohne weitere EC-Schreibzugriffe oder einen Fault-Zustand auszulösen. Die Anwendung meldete den Fehler und brach die Aktivierung ab. In späteren Revisionen wurde die Integration durch weitere Tests zur Lüftersteuerung, zum Fan Boost und zur Wiederherstellung nach Systemereignissen abgesichert.

- **Erkennung des Hibernate-Status:** Die regelmäßige Statusabfrage ohne Root-Rechte überschrieb alle 1,2 Sekunden den zuvor durch den privilegierten Helper bestätigten Hibernate-Status. Ursache waren die fehlenden Leserechte auf das Initramfs. Die Statusverwaltung wurde daraufhin angepasst, sodass ein verifizierter Zustand nicht mehr durch eine unvollständige Abfrage überschrieben wird.

- **Dimensionierung des Hibernate-Swaps:** Die ursprüngliche Größenempfehlung entsprach faktisch einer Mindestgröße von 48 GiB. Statt eines festen Wertes berücksichtigt die spätere Implementierung die vom Kernel vorgesehene Abbildgröße (`image_size`) und den verfügbaren Arbeitsspeicher. Die Empfehlung ergibt sich aus dem größeren Wert von `image_size` und 40 % des RAM. Die maximal auswählbare Größe wird durch den Arbeitsspeicher und den verfügbaren Speicherplatz unter Berücksichtigung einer Reserve von 16 GiB begrenzt.

- **Integration des System-Trays:** Beim Systemstart wurden zunächst unbekannte Zustände angezeigt, die trotz späterer Aktualisierung bestehen bleiben konnten. Die Ursache lag in der D-Bus-Kommunikation: Während `LayoutUpdated` Änderungen der Menüstruktur signalisiert, benötigt GNOME AppIndicator für die Aktualisierung bestehender Menüeinträge das Signal `ItemsPropertiesUpdated`. Die Implementierung wurde entsprechend angepasst und die Statusverwaltung vom geöffneten Anwendungsfenster entkoppelt.

- **Darstellung der Akkuladeprofile:** Ein ausgewähltes Eco-Profil konnte zunächst den Eindruck erwecken, auf der Hardware aktiv zu sein, obwohl die Firmware nach einer Wiederherstellung bereits zu High Capacity zurückgekehrt war. Die Benutzeroberfläche unterscheidet deshalb zwischen der aktuellen Auswahl, der gespeicherten Einstellung, dem zuletzt angewendeten Profil und dem tatsächlich auf der Hardware aktiven Zustand.

- **Identifikation von Lüfterprofilen:** Nach dem Anwenden eines vordefinierten Profils konnte dessen Identität verloren gehen und stattdessen `custom_lcc_curve` angezeigt werden. Die Zuordnung erfolgt nun anhand einer exakten Übereinstimmung der Lüftertabellen. Abweichende Tabellen werden weiterhin als benutzerdefinierte Lüfterkurven behandelt.

- **Zusammenspiel von Fan Boost und Akkuladeprofilen:** Bei einem aktiven Eco-Profil hielt das Batteriemodul die EC-Ownership, wodurch das Lüftermodul die Aktivierung von Fan Boost im automatischen Betriebsmodus verweigerte. Die Lösung bestand in einer koordinierten, vorübergehenden Freigabe und anschließenden Wiederherstellung der Batterie-Ownership. Der bereits verifizierte Read-Modify-Write-Zugriff auf Bit 6 blieb unverändert. Zusätzliche EC-Registerzugriffe waren dafür nicht erforderlich.

- **Darstellung des tatsächlichen Hardwarezustands:** Während der Integration wurden verbliebene simulierte Datenquellen und Platzhalter aus dem ursprünglichen Prototyp entfernt. Die Benutzeroberfläche unterscheidet nun zwischen der ausgewählten Lüfterkurve, dem tatsächlichen Hardwaremodus, Fan Boost, thermischen Sicherheitsrückfällen und Fehlerzuständen. Fehlende Messwerte werden nicht durch künstliche Werte ersetzt.

Die Systemintegration zeigte, dass eine funktionierende Hardwaresteuerung allein nicht ausreicht. Ebenso wichtig ist eine konsistente Zustandsverwaltung über sämtliche beteiligten Komponenten hinweg. Insbesondere muss die Benutzeroberfläche den tatsächlichen Hardwarezustand darstellen und darf diesen nicht aus gespeicherten Einstellungen oder zuletzt ausgeführten Befehlen ableiten.

### 15.4 Ressourcenverbrauch und Schreibverhalten

Neben der Hardwaresteuerung wurde auch der Ressourcenverbrauch der Anwendung untersucht. Dazu wurde die Version 5.1.2-4 auf dem XMG FUSION E24 in verschiedenen Betriebszuständen vermessen.

| Komponente | RSS | PSS | CPU-Auslastung (ein Kern) |
|---|---:|---:|---:|
| GUI (GPUI, Wayland, aktive Telemetrie) | 185–190 MiB | ca. 91 MiB | 0,79 % |
| Tray-Betrieb | ca. 21 MiB | ca. 18 MiB | 0,33 % |
| Fan-Service | – | ca. 24 MiB | 0,10–0,12 % |

Während der Messungen wurden weder bei geöffneter Benutzeroberfläche noch im Tray-Betrieb oder beim alleinigen Betrieb des Fan-Service persistente Schreibzugriffe durch LCC festgestellt. Auch im Systemjournal entstanden während dieser Messzeiträume keine LCC-bedingten Einträge.

Schreibzugriffe zur Speicherung von Einstellungen oder bei bestimmten Systemereignissen bleiben davon unberührt.

Die Lüfterregelung selbst erfolgt autonom durch die Firmware. Periodische Schreibzugriffe auf den Embedded Controller sind daher nicht erforderlich. Der Watchdog des Kernelmoduls überwacht lediglich den Lebenszyklus der Hardwaresteuerung über einen Lease- und Timer-Mechanismus. Ein kontinuierlicher PWM-Regelkreis im Userspace ist nicht notwendig.

### 15.5 Kompatibilitätsarchitektur und Grenzen

Die letzte Ausbaustufe ersetzt eine globale Exact-DMI-Sperre durch ein geschichtetes Modell:

- **Ebene A:** Plattform-/Firmware-Identität aus DMI, BIOS und EC.
- **Ebene B:** unabhängige Komponentenerkennung (CPU-Performance-Schnittstelle, `hwmon`, EC-Abhängigkeit, ITE-`048d:600b`-HID-Deskriptor).
- **Ebene C:** Feature-Status pro Funktion in Rust, Helper, Installer, Diensten und Kernelmodulen.

Zustände: **Verified Hardware** (exakte E24-Referenz), **Experimental Compatibility** (gleiche/verwandte Plattform) und **Unknown Hardware Platform**. EC-aktive Fan-/Batteriefunktionen bleiben außerhalb der verifizierten Referenz gesperrt; RGB kann auf einem passenden einzelnen ITE-Controller als experimentell erkannt werden, aktiviert aber niemals EC-Fan-/Batteriesteuerung. Für verwandte Plattformen wie `GM6IXxB_MB1` oder `GM7IXxN` gibt es lediglich öffentliche Hinweise auf eine gemeinsame ODM-Familie – keine eigene physische Qualifikation und keine Kompatibilitätszusage.

---

## 16. Ergebnisse, Einschränkungen und offene Forschungsfragen

### 16.1 Ergebnisse der Hardwarevalidierung

Die folgende Übersicht fasst die wesentlichen Ergebnisse der Untersuchungen und der praktischen Tests am XMG FUSION E24 zusammen.

| Bereich | Ergebnisse |
|---|---|
| ACPI-/EC-Kommunikation | Identifikation der Schnittstelle `INOU0000`, der Methoden `ECRR` und `ECRW`, des 64-KiB-Speicherfensters sowie der 6-ms-Aufruferkonvention. Fehlende Bereichsprüfung innerhalb der AML-Methoden festgestellt. |
| Ownership | Rekonstruktion der Zustände von `0x0741`: inaktiv (`0x00`/`0x04`), aktiv (`0x01`/`0x05`). Eigenständige Änderungen von Bit 2 durch die Firmware beobachtet. Maskierte Zustandsübergänge und Wiederherstellung erfolgreich getestet. |
| Fan Boost | Softwareseitige Aktivierung und Deaktivierung über Bit 6 von `0x0751` mittels Read-Modify-Write. Keine Schreibzugriffe auf `0x0767`; `0x0768` dient ausschließlich der Statusabfrage. Funktioniert auch bei aktiver benutzerdefinierter Lüfterkurve. |
| Lüftertabelle | Rekonstruktion der 96 Byte großen Tabelle, der getrennten CPU- und GPU-Kanäle sowie der Steuerbits in `0x07C5` (Bit 7) und `0x07C6` (Bit 2). Aktivierung erst nach vollständiger Tabellenübertragung. Tests mit 60, 80 und 100 % Lüfterleistung, vollständig geleerter Tabelle (`00×96`) und Aktualisierung von 47 Byte bei bestehender Tabelle. |
| Native Lüfterkurven | Rekonstruktion der oberen und unteren Temperaturschwellen sowie der zugehörigen Lüfterleistung. Selbstständige Abwärtsübergänge beider Kanäle ohne weitere Schreibzugriffe durch das Betriebssystem. CPU-Hysterese anhand der diagnostischen Lüfterkurve v4 (`raw160 ↔ raw180`) vollständig untersucht. Temperaturplateaus und Anlaufverhalten vermessen. |
| Lebenszyklus der Lüftersteuerung | Erneute Übernahme mit drei Schreibzugriffen, Profilwechsel beziehungsweise Initialisierung aus einer leeren Tabelle mit 99 Schreibzugriffen und Rückkehr zur Firmwaresteuerung mit drei Schreibzugriffen. Kernel-Watchdog unter `SIGSTOP` und `SIGKILL` getestet. Verhalten bei Systemstart, Herunterfahren, Suspend, Resume und Hibernate einschließlich Profilerhalt und erneuter Anwendung untersucht. |
| Akkuladeprofile | Funktionale Rekonstruktion der Profile High Capacity, Balanced und Eco über Bits 5:4 von `0x07A6` unter Berücksichtigung der Ownership. Rücklesekontrolle, Wiederherstellung und Koordination mit der Lüftersteuerung erfolgreich getestet. Weitere Tests umfassten Dienstneustarts, `SIGKILL`, Netzteilwechsel, Suspend, Hibernate und Systemneustarts. |
| Tastaturbeleuchtung | Rekonstruktion des HID-Protokolls des ITE-Controllers (`048d:600b`), aller zwölf Beleuchtungseffekte und des UserMode mit 116 physischen Tasten-IDs. Helligkeitsstufen 0/8/22/36/50, Geschwindigkeit, Effektrichtung, UserMode-LUT und Musik-Zeilenprotokoll untersucht. Inaktivitätsabschaltung und Profilverwaltung implementiert und getestet. Keine NVRAM-Schreibzugriffe. |
| CPU-Turbo | Unabhängige Aktivierung und Deaktivierung über die Linux-Schnittstelle `no_turbo` mit anschließender Rücklesekontrolle. Keine EC-Ownership erforderlich. |
| Hibernate | Einrichtung einer Testkonfiguration mit 48 GiB Swap, Dracut-Resume und der EFI-Variable `HibernateLocation`. Erfolgreiche S4-Zyklen, verzögerte Wiederanwendung der Hardwareprofile und Beobachtung des EC-Resets nach S4. |

### 16.2 Grenzen der bisherigen Untersuchungen

Trotz der umfangreichen Untersuchungen konnten nicht alle Funktionen und Zusammenhänge der Firmware vollständig entschlüsselt werden. Einige Fragen bleiben offen, andere Funktionen wurden bewusst nicht implementiert.

- **Frei wählbare Ladegrenze:** Eine feste prozentuale Ladegrenze konnte auf dem untersuchten E24 nicht realisiert werden. Schreibzugriffe auf `0x07B9` und `0x07D0` wurden aus Sicherheitsgründen ausgeschlossen. Der NVRAM wurde nicht verändert. Auch die genaue Bedeutung des mutmaßlichen Batterietemperaturregisters `0x04A2` bleibt ungeklärt.
- **Auswirkungen der Ladeprofile auf die Akkugesundheit:** Die Firmware übernimmt die nativen Ladeprofile. Bei den untersuchten Ladevorgängen bis 100 % ließ sich jedoch keine messbare Strom- oder Kapazitätsbegrenzung feststellen. Aussagen über langfristige Auswirkungen auf die Akkugesundheit (State of Health) sind daher nicht möglich.
- **Reststrom bei vollständig geladenem Akku:** Während bei Balanced und Eco im Zustand `Full` noch etwa 306–340 mA gemessen wurden, lag der Wert bei High Capacity bei 0 mA. Welcher Firmware-Algorithmus für diesen Unterschied verantwortlich ist, bleibt offen.
- **Temperaturabhängige Lüftersteuerung:** Die genaue Vergleichslogik (`>`, `>=`, `<`, `<=`), mögliche Temperaturfilter, interne Wartezeiten und die Auswahl des verwendeten Temperatursensors konnten nicht abschließend bestimmt werden. Die beobachteten Schaltpunkte, beispielsweise bei 66 und 59 °C mit der vierten diagnostischen Lüfterkurve, sprechen für eine strikte Vergleichslogik, reichen aber nicht als eindeutiger Nachweis aus.
- **GPU-Hysterese:** Temperaturabhängige Übergänge des GPU-Lüfterkanals wurden beobachtet, darunter `raw180 → raw160 → raw180`. Die Hysterese wurde jedoch nicht mit derselben Detailtiefe untersucht wie beim CPU-Kanal.
- **Verhalten des zweiten Lüfters nach der Wiederherstellung:** Nach der Rückkehr zur automatischen Firmwaresteuerung wurde mehrfach ein vorübergehender Stillstand des zweiten Lüfters beobachtet. Die Firmware nahm den Betrieb selbstständig wieder auf. Ob dieses Verhalten durch die interne Lüfterlogik, Hysterese, die geleerte Lüftertabelle oder zeitliche Abläufe verursacht wird, konnte nicht eindeutig geklärt werden.
- **Unbekannte EC-Bits:** Die Bedeutung von Bit 3 in `0x07C5` (beobachteter Wert `0x28` nach Resume) sowie Bit 3 in `0x0741` bleibt ungeklärt. Diese Bits werden von der Implementierung nicht gezielt verändert.
- **Dauerhafte Speicherung der RGB-Einstellungen:** Eine Speicherung im NVRAM wurde weder untersucht noch implementiert.
- **RGB-Protokoll:** Einzelne Bestandteile des Protokolls konnten funktional rekonstruiert werden, ohne ihre genaue Bedeutung vollständig zu entschlüsseln. Dazu gehören die Initialisierungsbytes von `0x1A`, die Interpretation von `0x12` als Commit-Befehl, Byte 5 (`0x08`) sowie `0x88`.
- **Musikvisualisierung:** Die Audioanalyse des Windows Control Centers wurde nicht rekonstruiert. Die unter Linux verwendete FFT- und RMS-basierte Visualisierung ist eine eigenständige Implementierung.
- **Farbkalibrierung:** Die Weißkalibrierung beruht auf empirischen Untersuchungen am verwendeten Gerät. Eine Übertragbarkeit auf andere Tastaturen oder Controller wurde nicht nachgewiesen.
- **Hardwarekompatibilität:** Die Ergebnisse beziehen sich auf das untersuchte Notebook mit seinem konkreten BIOS- und EC-Stand. Andere Modelle und Firmwareversionen müssen gesondert untersucht werden.
- **Langzeitstabilität:** Die Funktionen wurden in zahlreichen kontrollierten Tests untersucht. Ein durchgehender 48-Stunden-Dauerlasttest sowie ein gesonderter Langzeittest mit gleichzeitig aktiver RGB-Steuerung, benutzerdefinierter Lüfterkurve und nativem Akkuladeprofil waren nicht Bestandteil der Untersuchungen.
- **Weitere Hardwarefunktionen:** GPU-Umschaltung, MUX-Steuerung, Overclocking, Undervolting, Spannungsänderungen und Schreibzugriffe auf Power-Limits liegen außerhalb des Projektumfangs.

### 16.3 Offene Forschungsfragen

1. Was genau macht die EC-Firmware mit `0x07B9` und `0x07D0`? Gibt es überhaupt einen nutzbaren harten Ladestopp, oder ist die Prozentgrenze auf dieser Generation nur ein Hinweis für eine Firmware-Heuristik?
2. Welcher Algorithmus erzeugt den Reststrom bei `Full` unter Balanced/Eco, und wirkt sich das langfristig auf die Zellspannung aus?
3. Welche exakte Temperaturquelle und Vergleichslogik nutzt die native Fan-Kurve für CPU und GPU, und wie werden Filterung/Dwell/Hysterese implementiert?
4. Warum stoppt der zweite Lüfter nach einem Custom-Restore kurzzeitig, und unter welchen Bedingungen ist das eine bewusste Firmware-Policy versus ein Restorationseffekt?
5. Welche Bedeutung haben die beobachteten Fremdbits an `0x07C5` und `0x0741`, und welche Firmware-Zustände werden durch sie repräsentiert?
6. Lässt sich der RGB-Weißpunkt auf andere Weise als über die fünf diskreten UserMode-Werte und das empirische E24-Preset stabilisieren? Welche Rolle spielt der Controller, welche das LED-Spektrum?

---

## 17. Fazit

Ausgangspunkt war eine einfache Erwartung: ein Ladelimit für den Akku unter Linux. Das Ergebnis ist deutlich größer – und in einem wichtigen Punkt kleiner – als ursprünglich gedacht.

**Größer**, weil aus einer statischen Analyse des Windows-Control-Centers eine vollständige, am Gerät validierte Hardwaresteuerung wurde:

- Das unscheinbare `INOU0000`-ACPI-Gerät entpuppte sich als Zugang zu einem 64-KiB-EC-Registerraum.
- Die native Firmware erwies sich bei Lüftern als autonomer Regelkreis, der einmal konfiguriert wird und danach ohne periodische Host-Schreibzugriffe arbeitet.
- Die Tastaturbeleuchtung entpuppte sich als eigenständiges ITE-HID-Protokoll mit Feature-Reports, Interrupt-OUT-Paketen, planarer Musik-Zeilenkodierung und einem diskreten UserMode-Farb-LUT.
- Die sichere Steuerung gelang erst, als Ownership, Split-Tabellen, Readback, Lease/Watchdog, Kernel-Recovery und thermische Fail-closed-Policies als zusammenhängende Architektur begriffen wurden – nicht als einzelne Registerschreibzugriffe.
- Die vergleichende Analyse mit TUXEDO Control Center, `tuxedo-drivers` und Upstream-Linux schärfte den Blick für Gemeinsamkeiten und Unterschiede: gemeinsame Uniwill-Register, aber unterschiedliche Kontrollarchitektur, Transportwege und Modellannahmen. Die TUXEDO-Quellen dienten als Vergleichsbasis, nicht als Nachweis für das Verhalten des XMG-Geräts.
- Am Ende steht eine native Rust/GPUI-Anwendung mit schmalem Root-Helper, zwei eigenen DKMS-Kernelmodulen, vollständigem Fan-/RGB-/Batterie-/Turbo-/Suspend-/Hibernate-Lebenszyklus und einer Offline-Testbasis aus über 1.700 Python-Tests, C-Harnesses mit ASan/UBSan und einer umfangreichen Rust-Testsuite.

**Kleiner**, weil die ursprünglich gewünschte frei einstellbare prozentuale Ladegrenze auf diesem Gerät nicht nachweisbar funktioniert. Der naheliegende Weg über `0x07B9` führte im kontrollierten physischen Versuch nur zu einem Taper, nicht zu einem Ladestopp. Die nativen Profile sind technisch beherrschbar, zeigen aber in den vollständigen Messungen bis 100 % keine messbare Kapazitäts- oder Ladestrombegrenzung; nur der Reststrom bei `Full` unterscheidet Balanced/Eco von High. Diese Grenze wurde nicht durch eine wirkungslose Prozentanzeige überdeckt, sondern dokumentiert und im Produkt als nicht unterstützt markiert.

Die methodische Lehre ist vielleicht der wichtigste Ertrag dieser Fallstudie:

- **Statische Analyse erzeugt Hypothesen, keine Wahrheit.** `0x046B`, `0x07D0`, die Reihenfolge von Fan-Tabellenzeilen und die vermeintliche Bedeutung von Byte 5 im RGB-Effektframe waren alle zunächst plausibel und alle zunächst falsch.
- **Eine VM ist ein hervorragender Hypothesengenerator, aber kein Hardware-Ersatz.** Sie zeigte, was das Windows-Programm versucht, und deckte die Ownership-Reihenfolge auf. Ob die E24-Firmware einen Wert hält, zeigte erst der physische Versuch – inklusive der überraschenden Reversion von `0x07A6` ohne Ownership.
- **Firmware-Emulation ist nicht gleich BIOS-Emulation.** Was gebaut wurde, war eine präzise nachgebildete ACPI-/EC-Schnittstelle mit passivem Registermodell und angepasster DMI-Identität. Das genügte, um das Originalprogramm zur Offenlegung seiner Befehle zu bewegen, aber nicht, um Firmware-Policy zu beweisen.
- **Sicherheit entsteht nicht durch „mehr Vorsicht“ im Allgemeinen, sondern durch konkrete Mechanik:** Allowlists, exakte Fingerprints, frische Reads, Ein-Schritt-Readback, unabhängige Watchdogs, klare Fehlerzustände, keine blinden Retries, keine Threshold-Aufweichung.
- **Fehlversuche sind Daten.** Die wiederkehrenden temperaturbedingten Abbrüche, die gescheiterte P2c-Tabelle, der Musik-Null-Out, der NVRAM-lose Weißvergleich und die falsche Eco-Attribution haben die Architektur erst zu der gemacht, die sie heute ist.
- **Die Grenzen der Messungen gehören zum Ergebnis.** Nicht bestätigte Funktionen bleiben von den nachgewiesenen Funktionen getrennt.

Am Ende bleibt die passende Beschreibung des Projekts wohl am ehesten die seines eigenen Einstiegs: Man wollte nur das Ladelimit setzen – und am Ende hatte man eine Fallstudie über ACPI, Embedded Controller, Firmware-Autonomie, HID-Protokolle, Kernelmodule, thermische Sicherheitsarchitektur und die Frage, wie viel man wirklich weiß, bevor man ein Byte in Hardware schreibt.

---

*Dieser Artikel beschreibt ein unabhängiges Open-Source-Forschungsprojekt. Die tatsächlich qualifizierte Hardware ist ausschließlich das XMG FUSION (E24) mit BIOS `N.1.07A08` und EC `1.23`. Für andere Geräte, Firmware-Stände oder Konfigurationen werden keine pauschalen Kompatibilitäts- oder Funktionszusagen getroffen.*
