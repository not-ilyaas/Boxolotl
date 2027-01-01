# Hyper-V Manager, feature by feature

**Yes**: built. **Partly**: built with a limit. **Planned**: possible, not built.
**No**: a Mac cannot do it. The Mac engines still have to prove themselves on
real hardware, see [PLAN.md](PLAN.md).

## Machines

| Hyper-V | Boxolotl | Notes |
| --- | --- | --- |
| New machine wizard | Yes | One screen instead of six |
| Quick Create | Yes | Ubuntu and Fedora, with your user and SSH key, and with a desktop if you like |
| Start, turn off, shut down, save, pause, resume, reset | Yes | Several machines at once too |
| Delete saved state | Yes | |
| Connect (screen window) | Yes | QEMU machines can also open in macOS's Screen Sharing |
| Rename, notes, settings | Yes | |
| Copies of a prepared machine | Yes | As templates. Hyper-V Manager needs an export and an import for that |
| Export, import in place, import a copy | Yes | Boxolotl's own folder format |
| Import from Hyper-V | Yes | Settings (`.vmcx` and the older `.xml`) and disks. Not checkpoints or saved memory. Real exports of Windows 11 give the right settings and disks, and machines of both generations started on a Mac |
| Move the machine or its storage | Yes | While it is off |
| Live migration | Partly | The disks move while it runs. Then QEMU machines pause and go on, Apple's shut down and start over there |
| Replica: recovery points, test, planned and unplanned failover, reverse | Yes | Over SSH. Every 1 minute to 1 day, up to 24 hourly states. One replica for each machine |
| Thumbnails | Partly | On the machine's page. With Apple's engine only while its window is open |
| Generation 1 (BIOS) | Yes | QEMU, emulated and slow on Apple silicon |

## Checkpoints

| Hyper-V | Boxolotl | Notes |
| --- | --- | --- |
| Tree, apply, rename, delete, delete subtree, export | Yes | |
| Checkpoint before applying | Yes | |
| Production checkpoints | Yes | Freezes the file systems through the guest agent |
| Standard checkpoints (with memory) | Partly | The machine pauses while memory is written. Not with NVMe disks in QEMU |
| Automatic checkpoints | Yes | |

## Hardware

| Hyper-V | Boxolotl | Notes |
| --- | --- | --- |
| Processor count | Yes | |
| Processor weight | Partly | A machine can step back for others, but not push ahead |
| Processor reserve and limit | No | macOS schedules by itself |
| Nested virtualization | Partly | M3 or newer with macOS 15 |
| Startup, minimum and maximum memory, weight | Yes | Dynamic memory needs a balloon driver in the guest. 4 GB stay with macOS unless you confirm |
| NUMA | No | Macs have one memory node |
| Hard drives, DVD drives, boot order | Yes | Virtio, NVMe, USB, and IDE or SATA for old systems |
| Physical hard disks | Partly | USB sticks and drives, while the machine runs. The disk that macOS runs from is never offered |
| Floppy drive | Yes | In machines with a BIOS |
| Storage limits (QoS) | Partly | QEMU only. A maximum, no reserved minimum |
| Shared drives | No | Clusters need disk reservations that neither engine has |
| Fibre Channel | No | |
| Secure Boot, TPM | Partly | QEMU. No Secure Boot for ARM guests. On Intel, its firmware has no keys, so it does not check what starts |
| Shielded machines | No | |
| Network adapters, legacy adapter, MAC address | Yes | |
| VLAN, bandwidth limit, MAC spoofing, DHCP guard, router guard, protected network, port mirroring | Yes | On every switch except NAT, and while the machine runs |
| Serial port | Yes | File or Unix socket instead of a named pipe |
| Graphics partitioning | No | Apple's engine gives macOS guests graphics by itself |
| Full screen, zoom of the machine's window | Yes | 50 to 200 %. Windows needs its driver and helper, macOS guests scale by themselves |
| Another screen size while the machine runs | Yes | It follows the window, or a size you choose. Windows needs its driver and helper |
| Ctrl+Alt+Delete and other special keys | Partly | In the Keys menu of QEMU machines. macOS keeps some shortcuts for itself, such as ⌘Tab |
| Enhanced session | Partly | Clipboard with Linux desktops, macOS and Windows guests, sound, shared folders, resizing |
| Type clipboard text | Yes | Paste in the machine's window or its menu. Works everywhere, also at a login prompt |
| Copy text from the screen | Partly | Hyper-V only takes a picture. Linux text consoles with the guest agent |
| Shared folders, Rosetta | Yes | Hyper-V has neither |

## Guest services

| Hyper-V | Boxolotl | Notes |
| --- | --- | --- |
| Shutdown, time, heartbeat, data exchange, backup, file copy | Yes | Uses the free QEMU guest agent |

## This computer

| Hyper-V | Boxolotl | Notes |
| --- | --- | --- |
| Automatic start with delay, automatic stop | Yes | At login instead of at boot |
| Manage other hosts | Yes | Over SSH |
| Private and NAT ("Default Switch") networks | Yes | Both engines |
| Forwarded ports (`Add-NetNatStaticMapping`) | Yes | In the settings of an adapter on a NAT switch, also while the machine runs |
| External and internal switches | Partly | Need macOS 26, where Apple opened them to every app |
| Switch extensions, SAN manager | No | |
| New, inspect, convert, compact, expand, shrink disks | Yes | Raw, VHD and VHDX; fixed, dynamic and differencing |
| Merge and reconnect differencing disks | Yes | |
| Default folders, confirmations, keyboard capture | Yes | Deleting always asks |
| Event log | Yes | |
| PowerShell module | Yes | The `boxolotl` command, with `--json` |
