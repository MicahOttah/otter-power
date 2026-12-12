# Implementation notes

Findings from the Dell Precision 7670 (BIOS 1.40, Windows 10 LTSC 21H2). Other
machines may differ.

## Platform profile

- BIOS attribute `ThermalManagement` in WMI namespace `root\dcim\sysman\biosattributes`.
  Values: `Cool`, `Quiet`, `Optimized`, `UltraPerformance`.
- `BIOSAttributeInterface.SetAttribute` is refused (`Status=4`) when a BIOS
  administrator password is set. Its own return value is always true; only
  `Status` tells the truth.
- Dell Optimizer's command line works with a password set:
  `do-cli.exe /configure -name=SystemPowerConfiguration.ThermalMode -value=<Cool|Quiet|Optimized|Ultra>`.
  It needs the `DellTechHub` service running. Read the attribute back afterwards.

## Energy performance preference

- Power scheme setting `PERFEPP`, GUID `36687f9e-e3a5-4dbf-b1dc-15eb381c6863`, 0 to 100 %.
- Mapping used: performance 0, balance_performance 25, balance_power 50, power 100.
- Write both the AC and DC values, then `PowerSetActiveScheme`.

## Boost mode

- Power scheme setting "Processor performance boost mode",
  GUID `be337238-0d82-4146-a960-4f3749d470c7`.
- 0 Disabled, 1 Enabled, 2 Aggressive, 3 Efficient Enabled, 4 Efficient Aggressive,
  5 Aggressive At Guaranteed, 6 Efficient Aggressive At Guaranteed.
- Absent from the scheme by default, which behaves as on. 0 is "No burst".

## Sustained limit and burst window

- Intel XTU controls 48 (Turbo Boost Power Max) and 66 (Turbo Boost Power Time Window).
- XTU's client assemblies are loaded by reflection from the XTU install folder.
- If `XTU3SERVICE` restarts under a running client, the session returns no
  controls. Drop the client and connect again.

## Adapter rating

- WMI `root\dcim\sysman\diagnostics`, class `LegacyDiags`, method `Execute`.
- Request: `EaxVal = A3 24 00 00`, `EbxVal = 00 06 00 00` (static design power).
  Answer in `EaxVal`, little endian, in watts: `F0 00 00 00` is 240 W.
- Call `ExecMethod` on `IWbemServices` with the object's `__PATH`, and set the
  parameters on the `__PARAMETERS` object from `GetMethod` directly.
- The `*Len` parameters must be `VT_I4` (not `VT_UI4`); the byte arrays must be
  `VT_ARRAY|VT_UI1`. Anything else fails quietly with `WBEM_E_INVALID_CLASS`.
- Needs Administrator.
- Not shown in the panel: the answer did not follow the adapter that was
  plugged in (a 60 W USB-C supply and the 240 W adapter both gave odd or stale
  values), so it is not reliable enough to display.

## GPU

- Power limit under load (`nvidia-smi -q -d POWER`): 55, 55, 90 and 102 W for
  the four profiles. `nvidia-smi -pl` is refused.
- Every `nvidia-smi` call wakes the GPU, so whether it is asleep is checked first.
- Sleep state: the device property `DEVPKEY_Device_PowerData` (`CM_POWER_DATA`),
  most recent power state at byte 4: 1 is D0 (awake), 4 is D3 (asleep). Read
  through SetupAPI; it does not wake the card.
- Fallback when that cannot be read: the NVIDIA driver's events 9007 (entered
  RTD3) and 9008 (left RTD3) in the System log. The driver does not always log
  9008: a card woken by a game or a shader compile stayed "asleep" by the
  events alone. Its event timestamps were also about two hours off, so events
  are ordered by record number.

## Not available

- Fan speed and DIMM temperature: no working source found on Windows.
