# Otter Power for Windows

The Windows version of Otter Power for the Dell Precision 7670. It lives in the
notification area and offers the same controls as the Linux applet: the Dell
platform profile, the CPU energy preference, the sustained power limit and the
burst window, plus the processor's boost mode, which Windows exposes and Linux
does not.

> **Warning: untested in this form.** This code was developed and tested on
> Windows, then moved into this repository and changed on Linux. Those changes
> (the installer's release mode, the static C runtime, `package.ps1`, the
> Program Files lookup for Dell Optimizer, and comment cleanups) have not been
> built or run on Windows yet. There is no release zip yet. If you build it,
> expect rough edges, and please report what breaks.

Please read the disclaimer in the [main README](../README.md#disclaimer) first.
Everything in it applies here too.

## Tested on

- Dell Precision 7670, BIOS 1.40, Intel Core i9-12950HX, NVIDIA RTX A4500 Laptop GPU
- Windows 10 IoT Enterprise LTSC 2021 (21H2)

## Dependencies

Otter Power does not bundle anything from Dell, Intel or NVIDIA. Install what
you need from the vendors' own sites. Each control that is missing its
dependency shows as unavailable, with the reason in the panel's notes.

| Needed for | Install |
|---|---|
| Sustained power limit, burst window, CPU temperature and package power | [Intel Extreme Tuning Utility (XTU)](https://www.intel.com/content/www/us/en/download/17881/intel-extreme-tuning-utility-intel-xtu.html) |
| Platform profile, adapter rating | [Dell Optimizer](https://www.dell.com/support/product-details/en-us/product/dell-optimizer/overview), with the **Dell TechHub** service enabled and running |
| GPU readings | The [NVIDIA driver](https://www.nvidia.com/en-us/drivers/) for your GPU (provides `nvidia-smi`) |

Notes:

- The Dell WMI interfaces used for the platform profile and the adapter rating
  were not present on the test machine until Dell's software was installed.
- On a machine with a BIOS administrator password, the platform profile can only
  be changed through Dell Optimizer's command line. Without a password, the
  firmware is asked directly.
- No Visual C++ redistributable or .NET install is needed. The C runtime is
  linked into the binaries, and the XTU helper runs on the .NET Framework that
  ships with Windows.

## Install

Download `otter-power-windows-VERSION.zip` from the Releases page, check it
against `SHA256SUMS`, and extract it. Then, from an elevated PowerShell in the
extracted folder:

```powershell
Set-ExecutionPolicy -Scope Process Bypass
.\install.ps1 -StartApp
```

This copies the binaries to `%ProgramFiles%\Otter Power`, registers the helper
service (`OtterPowerHelper`, running as LocalSystem) and adds the applet to your
Run key so it starts at logon. The applet itself runs unprivileged.

The binaries are not signed, so Windows SmartScreen may warn about them.

## Uninstall

From an elevated PowerShell in the same folder:

```powershell
Set-ExecutionPolicy -Scope Process Bypass
.\uninstall.ps1
```

Add `-Purge` to remove the saved settings as well.

## What it does

**Controls**

- Platform profile: Cool, Quiet, Optimized, Ultra Performance (the Linux applet's cool, quiet, balanced, performance)
- CPU energy performance preference
- Sustained power limit: 55, 65, 75 or 80 W
- Burst window: No burst, 10, 28 or 56 s
- Boost mode: the six Windows modes that leave the boost on
- Optional text on the tray icon

**Monitoring**

- Package power, CPU clock, throttle state
- Power source, with the adapter's rated wattage when the firmware reports it
- GPU power limit, temperature, power, load and VRAM (only while the GPU is awake)
- CPU and NVMe temperatures

The fan speed and the DIMM temperature are not available on Windows and show as `n/a`.

**Settings** are saved in `%ProgramData%\OtterPower\settings.json` and re-applied
when the service starts and after resume.

## What I measured on my unit

The GPU power limit `nvidia-smi` reported under load, for each profile:

| Profile | GPU limit |
|---|---|
| Cool | 55 W |
| Quiet | 55 W |
| Optimized | 90 W |
| Ultra Performance | 102 W |

These are lower than under Linux (55, 55, 110 and about 122 W) for the same profiles.

## Building from source

Needs Rust with the `x86_64-pc-windows-msvc` target and the Visual Studio build
tools (for the linker and the C# compiler). Intel XTU is not needed to build:
the XTU helper finds XTU's own assemblies at run time.

```powershell
.\package.ps1
```

This builds everything and writes `dist\otter-power-windows-VERSION.zip`. To
install straight from the checkout instead, run `.\install.ps1` from an elevated
PowerShell, which builds first.

Tests:

```powershell
cargo test --workspace
```

Implementation notes are in [docs/notes.md](docs/notes.md).

## License

GPL-2.0-or-later. See [LICENSE](../LICENSE).
