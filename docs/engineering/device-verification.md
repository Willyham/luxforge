# Device verification

Status: the port, its scripted device and the probe are implemented and verified on Linux, where the platform backend reports devices as unsupported. The macOS backend compiles for `aarch64-apple-darwin` and has not run: nothing about a real camera or phone is claimed until the probe has run on the M4.

`luxforge-devices` is the one port a connected camera or phone is read through ([connected cameras](../design/connected-cameras.md#reading-from-a-device)). Its coverage in `quick` is the scripted device; real hardware is a separate native check with its own evidence.

## Contract

- **The scripted device is the unit tier's device.** `ScriptedDevices` is part of the crate's public API, so the core's lanes, the desktop and `xtask` drive the port without hardware on every platform. It runs behind the same per-device threads and shared rules (the bounds of a read, a fetch that leaves no partial file and replaces nothing) as the platform backend, so those rules are tested once and hold for both.
- **Contract tests** (`crates/luxforge-devices/tests/contract.rs`) cover the device list and its notifications, a subscriber that is never waited on, the listing's fields, ranged reads at their boundaries (an empty range, the end of the file, past it, across it, and the 4 MiB bound), an unlisted file, thumbnails, a whole-file fetch with its progress, a destination that exists, cancellation between ranges and during a hand-over, a request cancelled while it waits, order on the device's one thread, a device without part reads, a locked device and one locked during a read, a disconnect at a chosen byte during a read, a fetch and a hand-over, a device error, the `Read + Seek` reader, and a platform without a backend.
- **Order comes from gates.** A test that must act while the device is busy installs `ScriptedDevices::before_each`, which the device's thread calls before answering each request, and holds the request there at a `luxforge_testbase::Gate`. The scripted device has no delay, sleep or gate of its own.
- **What reached the device is recorded.** `ScriptedDevices::requests` lists every request a scripted device received: a listing, a ranged read, a thumbnail or a whole-file hand-over. The port declares nothing else, so a test that wants to prove a journey only read from a device compares that list.
- **Real hardware is never a `quick` requirement.** No ordinary test opens a platform device. A missing camera or phone leaves the native check unrun and recorded as such, not passed.

## The probe

`cargo xtask device-probe --output NEW_DIR` waits up to 20 s for the platform to report a device, lists the first unlocked one, reads ranges of the largest file of each of its two largest kinds (the start, middle and end at 64 KiB, the start and end at 1 MiB, and the start at 4 MiB), reads the first eight files' thumbnails, and writes `report.json`: the discovery and listing times, counts and bytes by kind, each range's time and SHA-256, each thumbnail's time and size, and whether the device answers part reads. It sends only the port's requests and writes nothing to the device.

The report names no file and holds no device name, serial number or identifier. A file is its extension and length.

Without a device, with only a locked one, with an empty one, when a read fails, or where the platform has no backend, the probe writes a report that says so and exits unsuccessfully.

`cargo xtask device-probe --output NEW_DIR --compare REPORT --card DIR` reads the ranges an earlier report recorded from the same card in a reader, mounted at `DIR`, and writes `comparison.json`. A recorded file is one on the card with its extension and length; a range is equal when such a file has the recorded SHA-256 there. Any unequal range, or a recorded file the card does not hold, fails the command.

## Native qualification, outstanding

On the M4 with the X100VI:

1. `cargo xtask device-probe --output NEW_DIR` with the camera connected and switched on. Keep the report.
2. Move the card to a reader and run the comparison against that report. Every range must be equal.
3. Run the probe with no camera connected: it must report `no-device` and fail.

These also settle what the backend assumes and has not seen: that the framework's objects may be used from the device's thread, that a locked phone's lock and unlock reach a device's delegate before a session is open, that original assets are listed when the presentation is set before the session opens, and how a file's path is spelled (it includes the storage's own folder name where the device reports one). A phone's qualification is separate and needs a phone.
