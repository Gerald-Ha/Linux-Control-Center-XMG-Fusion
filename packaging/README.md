# Linux Control Center for XMG — Package Notes

This directory (and the adjacent `debian/` metadata) builds the regular Debian
package `linux-control-center-xmg` for Ubuntu/XMG FUSION (E24).

- Binary: `/usr/bin/lcc`
- Private runtime modules and helper: `/usr/lib/linux-control-center-xmg/`
- DKMS source: `/usr/src/linux-control-center-xmg-<version>/`
- Kernel modules (DKMS): `/lib/modules/<kernel>/updates/dkms/`
- Build inputs: `../runtime/` (kernel-module, Python runtime, RGB and header sources)
- Services: `xmg-fan-lifecycle.service`, `xmg-fan-lifecycle-sleep.service`,
  `lcc-rgb-bundle.service`
- Desktop entry: `/usr/share/applications/linux-control-center-xmg.desktop`
- Icons: `/usr/share/icons/hicolor/*/apps/linux-control-center-xmg.*` and
  `/usr/share/icons/hicolor/scalable/status/linux-control-center-xmg-symbolic.svg`

Build with `./packaging/build-deb.sh`; install with
`sudo apt install ./packaging/out/linux-control-center-xmg_<version>_<arch>.deb`.
See the systemd units in `packaging/systemd/`, the maintainer logic in
`packaging/maintainer/` and the `debian/` metadata for install/uninstall/upgrade,
kernel, Secure Boot and hibernate behavior.

Versioning: the Debian package version is always the plain LCC application version (for example `5.1.12`), with no Debian revision suffix. `build-deb.sh` enforces that `Cargo.toml`, `debian/changelog` and the DEB version match.
