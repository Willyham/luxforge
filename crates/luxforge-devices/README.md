# luxforge-devices

Cameras and phones connected by cable, read through one port: the devices connected now and
their notifications, a device's files, ranged reads (at most 4 MiB each), thumbnails and whole-file
fetches that leave no partial file. Each device has one thread serving a bounded priority queue.
The design is [connected cameras](../../docs/design/connected-cameras.md#reading-from-a-device).

- `Devices::start(events)`: the platform's devices. macOS uses ImageCaptureCore, whose calls run
  on the main thread; a command-line tool wraps its work in `serve_main_thread`. Linux and Windows
  report `supported() == false` and no device.
- `scripted::ScriptedDevices`: scripted in-memory devices behind the same port, for other crates'
  tests (files, delays, a missing part-read capability, locks, gates and a disconnect at a chosen
  byte).
- `cargo xtask device-probe --output NEW [--compare CARD_DIR] [--transfers]`: a read-only report
  on a real device, with `--transfers` timing whole-file reads each way the platform offers.

The crate depends on no workspace crate, holds the only ImageCaptureCore binding, reads the USB link's
speed from the IORegistry, and allows
`unsafe` only in its macOS module. It never deletes, renames, writes to or sends a command to a
device.
