# LCC Runtime and Kernel Module Sources

This directory contains the complete non-Rust source inputs required by
`../packaging/build-deb.sh` to build the `linux-control-center-xmg` Debian
package without the internal research tree:

- `xmg_core/`: Python runtime modules for Turbo control, settings and the
  native RGB reference/backend.
- `tools/fan_lifecycle/`: productive fan/battery lifecycle service, CLIs,
  profile storage, power-profile and hibernate helpers, plus the validated
  known-profile registry.
- `tools/rgb_native/`: qualified privileged RGB backend for the root-only
  bundle.
- `tools/p2a_ownership/`, `tools/battery_product/`, `kernel/`: qualified
  kernel-module sources, shared generated/validated headers and the kstubs
  required for the offline DKMS build.

Relative include paths are intentionally preserved so kbuild/DKMS can build
the modules from the staged `/usr/src/linux-control-center-xmg-<version>/`
tree without changes. All files are part of Linux Control Center for XMG and
are licensed under `GPL-2.0-or-later`; see `../LICENSE` and `../debian/copyright`.
