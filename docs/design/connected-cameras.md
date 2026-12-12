# Connected cameras and copying on Develop

Status: decided and authorized. Copying on Develop from a card is implemented; connected cameras are implemented behind the off-by-default `sources.devices` flag and verified over the scripted device, and their qualification on the M4 with real devices remains ([device verification](../engineering/device-verification.md)). The [task plan](../../tasks/library/connected-cameras.json) carries the work. This design covers two things that arrive together: a camera or phone connected by cable as a source in Select, and Develop copying picks from a camera or card to a folder on disk. It extends the [catalog](catalog.md), whose rules stand wherever this design does not say otherwise.

## Why

A camera connected by USB does not mount as a volume. It speaks PTP, a protocol that lists objects and hands over their bytes, and Select's sources are the mounted volumes with a `DCIM` folder. So a Fujifilm X100VI on a cable is invisible to Luxforge while the same card in a reader is a card. Most current cameras behave this way, and so does every phone ([benefit for all photographers](../decisions.md#owner-workflow-priorities)).

A camera's files have no path, so the catalog cannot point at them as it points at a card's. That forces the storage question the catalog left open ([P8](catalog.md#proposals)): Develop copies the picks to disk. Once that exists, a card's picks should use it too, because a catalog that points at a card loses its originals when the card is formatted.

## Decisions

Made by the owner on 2026-12-12, recorded in [decisions](../decisions.md#connected-cameras):

- **Browse in place, copy only the picks.** A connected camera is browsed, organized and picked from where it is, as a card is. Develop N copies the picked files to disk, verifies them, and the catalog points at the copies. Nothing else is copied.
- **One originals folder.** Copies go to a folder set once in Settings (default `~/Pictures/Luxforge`), in a dated folder per capture day. Develop's confirmation shows where; it does not ask each time.
- **Cards too.** Develop from a card copies its picks to the originals folder by default. Leaving them on the card, with the catalog pointing at it, stays available.
- **Phones too.** Any device the platform reports as a camera is a source, iPhones and iPads included.

Recorded defaults the owner can revise:

- macOS first, through ImageCaptureCore. Linux and Windows answer that connected devices are not supported there; their backends are later work with no plan yet. Copying on Develop from a card works on every platform.
- The dated layout is `<originals>/<YYYY>/<YYYY-MM-DD>/<file name>`, by the photograph's camera-local capture day, and `<originals>/Undated/<file name>` without one. It does not follow catalog folder names, which the person may rename.
- A RAW file and the camera's JPEG beside it are copied together when the pair is picked; the catalog develops the RAW, as now.
- A phone's files are read as the phone stores them, never as the platform's converted copies. Only JPEG and DNG are shown, since Luxforge reads no HEIC or video; the view says how many items it does not show.
- Connected devices are behind the off-by-default `sources.devices` flag until they are qualified on the M4 with a real camera. Copying from a card is not flagged.
- Files a camera writes while it is connected appear at the next refresh or reconnection, not live.

## What the platform gives

Read from the owner's X100VI over USB on the M4 with a read-only probe (2,194 objects, 112 GB), as the basis of the design below, not as a performance claim:

| Question | Answer |
| --- | --- |
| Listing | The whole object list arrives within 0.1 s of the session opening, each file with its name, folder, length, file dates, pixel size, orientation, whether it is RAW, and a JPEG's link to its RAW. The device itself is reported about 2.7 s after browsing starts |
| Reading part of a file | Works at any offset: 64 KB in 5–46 ms, 4 MB in about 150 ms, the last megabyte of an 86 MB file in 41 ms. About 28 MB/s sustained on that connection, so 3 s for a whole RAF |
| Thumbnails | 7 KB in 6–9 ms a file |
| Metadata | The platform's own metadata request fails for RAF and answers a JPEG's EXIF. Luxforge reads headers itself from the file's first bytes, as on disk |
| Identity | The device has a persistent identifier and a serial number. A file has no fingerprint and no stable identity beyond its place, length and dates |
| Writing | The device accepts deletes and PTP commands. Luxforge sends none |

A camera that refuses part reads is handled ([reading](#reading-from-a-device)), since PTP makes them optional.

## Behaviour

### In Select

- **The source.** The sources panel's **Cards** section becomes **Cameras and cards**. A connected device is a row named as the device names itself ("X100VI", "Anna's iPhone"), with how many photographs it holds once listed. Connecting one while Select is open shows the card notice ("X100VI connected", "Nothing is copied or changed", **Browse**, **Not now**).
- **Browsing** is a card's: the same grid, grouping into days, cameras and moments, RAW+JPEG pairs, loupe, focus check, compare and picks. The grid draws at once from the listing, soft thumbnails first, and sharpens as previews are read.
- **A locked phone** is a row that says so ("Unlock the iPhone and trust this Mac"), and becomes browsable when the platform reports it unlocked. Nothing is retried on a timer.
- **Disconnecting** leaves the device's row out of the section. A view of it stays on screen from the index and its cached previews, marked offline as an unmounted volume's folder is; picks stay picked and Develop reports them offline. Reconnecting the same device reconciles by signature: unchanged files keep their rows, picks and previews.
- **Nothing on the device changes.** Luxforge never deletes, renames, locks or writes anything on a camera, phone or card, and offers no "delete after copying".

The desktop's Select is implemented over `device.list` and verified against a real owner over the scripted port (`tools/cargo-cached test -p luxforge-app connected_camera`) and by the rendered `connected-camera` scenario:

- **The rows.** Devices are listed above the cards under **Cameras and cards**. A row's second line says `listing…` while the device is listed, `unavailable` when its last listing failed, and `reading whole files` for a device without part reads; its count is the photographs the listing found. A locked phone's row is dimmed, does nothing when pressed and carries the unlock sentence beneath it, naming the device ("Unlock the iPhone and trust this Mac", "this computer" elsewhere than macOS).
- **The view.** A row and the notice's Browse send `index.refresh` and then `browse.view` of `{kind: device, device_id}`, as an independent client does. The title names the device and says how many items it holds that Luxforge does not show ("4 photographs · 1 item not shown"), or `offline` once the device has left.
- **The notice** is offered for a device that becomes browsable while Select is shown: connected, or unlocked. A device already connected when Select first reads its sources gets a row and no notice, and a locked phone gets none until it is unlocked. Its body says the count once listed ("4 photographs. Nothing is copied or changed.").
- **Following.** The desktop never polls. The owner records a `device-watch` event when what `device.list` names changes (a device connected, taken away, locked or unlocked); the desktop's event sync sees it and reads the sources again while Select is shown, and a listing's begin and end reach it as a card's do. A device that leaves makes the view of it stale, so it is evaluated again and drawn offline.
- **The flag.** With `sources.devices` off, or where the platform has no backend, the section holds the cards alone under the same heading and the desktop sends no `device.list`. Turning the flag on or off while Select is shown reads the sources again.
- **Evidence runs.** `--evidence-devices DIR`, accepted only beside `--evidence-dir`, stands scripted cameras in for the platform's devices: each subfolder of `DIR` is a camera named by it, holding that folder's files. The evidence script's `{"select": {"device": {"connect": NAME}}}` and `{"disconnect": NAME}` steps plug one in and take it away, and `{"select": {"notice": "browse"}}` or `"not_now"` presses the notice's buttons. The flag is still turned on through Settings, as a person turns it on.

### Developing picks

Develop N's confirmation gains one sentence per camera or card in the picks, in place of today's removable-media sentence:

- For a camera: "18 photographs will be copied from X100VI to Pictures › Luxforge (1.4 GB)."
- For a card: the same, with **Leave them on the card** beneath, which is today's behaviour (the catalog points at the card).
- Picks whose bytes are already in an indexed folder still offer **Use the copies in indexed folders**, on by default, and those are not copied again: the sentence then says how many have copies and that the others will be copied, with the others' bytes.
- The folder is named from the person's home folder ("Pictures › Luxforge"), and by its whole path elsewhere. While something is copied the confirmation's footer says the card or camera is untouched.

Develop then, for each such pick, copies the file, verifies the copy and develops the copy. The photograph's original is the copy; the camera or card is not referenced afterwards. A batch's progress counts copying ("Copying 3 of 18").

- **The copy.** The file's bytes are streamed to a temporary file in the destination folder while their SHA-256 is computed, flushed to disk, read back and compared with that hash, given the source's modification time, then renamed into place without replacing anything. A copy that does not verify is deleted and the pick fails with `read-error` and stays picked. The fingerprint computed during the copy is the catalog's, so the file is hashed once.
- **Names.** A file already at the destination with the same name and the same bytes is used as it is. One with the same name and other bytes is never overwritten: the copy takes the next free suffix (`DSCF0001-2.RAF`).
 Both are checked on the Develop lane's worker as the job starts, so the job ends failed with that error; a file whose name already holds a file of its length in its folder is not counted, so a second Develop of the same picks needs no room.
- **Cancel and failure.** A cancelled or failed Develop keeps what it committed, as now. A partial temporary file is deleted; a completed copy whose batch did not commit stays on disk and the next Develop finds it by name and bytes. A file is copied before it is interpreted, from the one read that hashes it, so a file Luxforge cannot open leaves its verified copy in the originals folder while its pick fails and stays picked.
- **Undo.** Undoing a Develop sends its photographs back and picks the source files again, as now. The copies stay on disk: Luxforge deletes no photograph file. Developing again reuses them.
- **In the catalog.** A camera's or card's file whose copy is a photograph in the catalog is marked "In the catalog" in the grid, matched by name, length and capture time without reading the device. A copy that took a suffixed name is not matched; developing its file again finds the copy by its bytes and links to its photograph.
- **Opening one file** from a card (Open, a drop, `--open`) still develops it where it is, since the person named that file.

A pick on a camera or phone is developed the same way, with these differences, implemented in the core and verified over the scripted port:

- **Always a copy.** A device file has no path for the catalog to point at, so there is no leaving it where it is: its photograph's original is the copy, or a copy in an indexed folder that proves to hold its bytes. The photograph names nothing of the device.
- **The fetch.** The device's own thread fetches the whole file into a hidden temporary file in the originals folder, a range at a time, or whole from a device without part reads. The Develop lane's worker only waits for it, and is woken by the answer or by a cancel, which stops the fetch after the range it is reading. The fetched file is read once, and the hash of that read is the catalog's fingerprint; the file itself then becomes the copy: flushed, read back, compared with that hash, given the device file's modification time and name, and put in place without replacing anything. A file larger than an original Luxforge reads is refused before it is fetched. The temporary file is placed by a link or rename, so the originals folder and its year and day folders are expected on one volume; a dated folder on another volume fails that pick's copy.
- **Only the picks' bytes.** A Develop asks the device for the bytes of the picked files and of a picked RAW file's paired JPEG, once each, and for nothing else: no listing, no thumbnail. A plan asks it for nothing.
- **Copies in indexed folders.** With **Use the copies in indexed folders**, a pick with a file of its name and length there is fetched and compared with it by SHA-256, and developed from the copy that matches; nothing is then written to the originals folder. Where no originals folder is to be copied into, the fetch is held in the system's temporary folder for the comparison.
- **A device that leaves.** A device that disconnects, locks or errors mid-copy fails that pick with `source-unavailable`; it stays picked, the partial file is deleted and the batches already committed stay. A pick whose device is not connected, or is locked, is offline: the plan counts it in `offline` and in no `removable` entry, and a Develop reports it `source-unavailable` without asking for anything. Developing again once the device is back completes it.

### Settings

General gains **Copy photographs from cameras and cards to**, a folder chooser showing the current folder, with **Use Default** beside **Choose Folder…**. It is the `originals_folder` preference: stored only when chosen, `~/Pictures/Luxforge` otherwise, taking effect at the next Develop. Changing it moves nothing. The default is the host's (`HostConfig::originals_default`): a run under `--data-root` or an evidence directory uses `originals` inside that root, so no automated run writes into the person's pictures.

## Model

### Devices

A connected device is a volume of kind `device` to the index: its identifier is derived from the platform's persistent device identifier, its label is the device's name, it is removable and it has no mount point. A device file is named by a **device locator**, the device's identifier and the object's path on it (`DCIM/100_FUJI/DSCF0001.RAF`), and its signature is its length and file dates.

- **A locator is never a path.** It is a distinct type from a filesystem path wherever the index, the preview lane and picks carry it, so no filesystem call can receive one. How the index stores it is the implementer's choice; the index's format marker rises.
- **No catalog format change.** A pick on a device file is stored in the catalog's existing columns, in a form that cannot be read as an absolute path. Photographs never name a device, because Develop copies first. If the implementation finds a catalog change unavoidable, that is a consequential scope change and a plan update, not a routine choice.

### A device in the index

Implemented in the core and verified over the scripted port, with a device's previews and Develop from it.

- **Identity.** A device's volume identifier is `volume-ptp` followed by the first 16 bytes, in hex, of the SHA-256 of the platform's persistent device identifier. It is the `id` `device.list` gives and the `device_id` `index.refresh` and `browse.view` take. The platform's identifier, which may carry a serial number, is neither stored nor shown.
- **The locator** (`DeviceLocator`, `catalog_types/locator.rs`) is the device's volume and the object's path. Where a file is (`FileLocation`) is a path on disk or a device locator, and only the first yields a path: a file's row, a view's row and a pick carry a `FileLocation`, and everything that opens, stats or copies asks it for its path, which a device file refuses with `source-unavailable` before any filesystem call. A merge refuses a device file that way; a Develop plans it as a device's pick and copies it through the device. The preview lane and the 100% region never ask a device file for a path: they read it through its device ([reading](#reading-from-a-device)), and answer `source-unavailable` while the flag is off or the device is away.
- **Stored form.** The index and a pick's `path` column hold `device:<volume id>` followed by the object's components, joined by the platform's separator. It is never absolute, so it is no file's path, and folder and subtree queries treat it as any stored path. The device's root is a `roots` row of kind `device` at `device:<volume id>` (index format 8). A pick's volume is the device's, recorded in the catalog's `volumes` with an empty mount point; `volume.list` leaves it out.
- **Signature.** A device file's signature is its length and its modification date, or its creation date when it has none; it has no file identity. A file whose locator, length and dates are what the index holds is unchanged: its row, its picks and its previews stay, and its header is read again only if it was never read.
- **Listing.** One `index-refresh` job asks the device for its file list, writes a row for each supported file and commits them, then reads the headers of new and changed files through ranged reads on the index lane's two header workers, newest first. Supported kinds are the index's, by extension; the other items, and anything hidden (a name or folder starting with a dot), are counted as `hidden` in `device.list`. A device without part reads is listed the same way, each header read from the whole file in the spool.
- **Connecting and leaving.** The index lane subscribes to the port and reads its device list on each notification. A device newly connected and unlocked is listed as a job no request made, as a mounted card is. One that disconnects or locks has its root marked offline from the notification, so its rows stay and show as unavailable. A listing the device leaves ends `source-unavailable` with what it committed, and marks no file unreadable. Connected again, the device is listed again and reconciled by signature.
- **`device.list`** is answered from the lane's last report, the index's rows and what the last listing learned; the calls made before the first report wait for it. `state` is `locked`, `listing` while a job lists the device or waits to, `unavailable` when its last listing failed on the device while it stayed connected, otherwise `ready`. `part_reads` is true until a listing finds otherwise.
- **The flag.** With `sources.devices` off, `device.list` answers `{supported: false, devices: []}`, `index.refresh` of a device is `not-ready`, and the host's port is never asked for: no browsing, no subscription and no device thread. Turned on, the lane follows the port from the next `device.list` or `index.refresh` of a device, or as a catalog opens. Rows a device left in the index stay readable either way.

### Reading from a device

A new crate, `luxforge-devices`, holds the platform binding behind one port, as `luxforge-watch` holds the watchers: it depends on no workspace crate and is the only place its FFI lives.

| Port operation | Use |
| --- | --- |
| Devices now, and a notification when one connects, disconnects, locks or unlocks | The sources section and `device.list` |
| List a device's files | The index lane's listing |
| Read a range of a file | Headers, embedded previews |
| A file's thumbnail | The grid's first stage |
| Fetch a whole file to a path, reporting progress, cancellable | Copy on Develop, and the spool |

- **One reader per device.** PTP serves one request at a time, so each device has one thread that owns its session and a bounded priority queue in the preview lane's order: the loupe's look-ahead and the 100% region, visible cells, headers, then the background. The queue (`device_reads`, shared by the index and preview lanes) hands the port one request at a time: a range, a thumbnail or a whole file. At most 16 requests wait in it, and a worker past that waits outside it. A request nobody wants any more leaves the queue; a running read is not interruptible below one range, so ranges are bounded (4 MiB): its worker is let go at once and the range ends on the device's thread. A whole-file hand-over stops after the range it is writing. The session stays open while the device is connected, and only the listing bypasses the queue.
- **The port's requests.** A request is a send on the device's bounded channel (64 requests), answered to a waiting handle or to a closure the device's thread calls. One cancelled while it waits never reaches the device. A read past the end of the file is empty, one across it is cut there, and neither an empty range nor one at the end reaches the device. A fetch writes a temporary file beside its destination and gives it the destination's name only when every byte has arrived, never replacing a file; it neither flushes nor verifies, which the copy on Develop does. A device file is also a `Read + Seek` reader that asks the device for a window at a time.
- **Never the UI or owner thread.** Every device call runs on the device's thread. The owner answers `device.list` from what the device threads last reported, as it answers the volume lists from the survey.
- **Headers.** The index lane lists a device as one `index-refresh` job. It writes a row per supported file from the listing alone, then reads each header through ranged reads into the header reader the disk path uses, newest files first.
- **Previews.** The grid's thumbnail stage is the device's thumbnail. The embedded stage and the loupe tier are extracted through ranged reads by the same extraction the disk path uses, over a reader that is a file or a device file. Tiers are cached by signature as a file's are, so a frame is read from the device once. A file is read in blocks of 256 KiB or as much as the reader asks for, up to one range, with at most two ranges of it held in memory. A device with no thumbnail for a file starts at the embedded stage.
- **The spool.** Work that needs the whole file as a path (the 100% check's development where the embedded preview is not full size, as on every Fujifilm; a RAW with no usable preview) fetches it into `<catalog>.index/devices/spool/`, bounded at 2 GiB with least-recently-used eviction and emptied before its first use in a session. A device with part reads fills it by ranges through the queue, another by the port's fetch. A spooled file carries the device file's modification date, so the disk readers take it for the indexed file; one in use is never evicted, a file that does not fit waits for room, and one larger than the whole spool is refused (`resource-limit`). The spool is a cache: nothing in the catalog names it.
- **A camera without part reads.** The port reports the capability with the listing; the platform names none, so the macOS backend learns it by asking for the first bytes of one file when the session opens. The core also learns it from the first block it asks of a file. Without it, the grid still draws from thumbnails, and a header or larger preview fetches the whole file through the spool, visible frames first; a file's header and previews share the one spooled copy. It is slower and says so in the device's row ("reading whole files").
- **Failure.** A device that disconnects, locks or errors mid-read fails that read with `source-unavailable`; a fetch leaves no partial file. The lanes treat the device as offline from the port's notification, not from a failed read. A preview that fails this way is not remembered as the file's failure: its cell stays pending and the read is made again when it is next asked for, as it is once the device is back.
- **Testing seam.** The port has a scripted in-memory implementation (files, delays, a missing capability, a lock, a disconnect at a chosen byte) that the unit tier drives the index, preview and develop lanes with. It records every request a device received. Real hardware is a separate native check, the read-only `device-probe`, and is never a `quick` requirement ([device verification](../engineering/device-verification.md)).

### macOS

ImageCaptureCore, through pinned `objc2` bindings where they cover the calls and locally documented FFI otherwise. Devices are browsed locally connected only (no network cameras), and only those on USB are kept: a card in a reader, which the framework also presents as a camera, stays a volume. Media is requested as original assets. The framework delivers its delegate messages on the main thread, where the backend only updates the device list and forwards; each device's requests are sent from its own thread and answered on the framework's queues. The backend is implemented and compiles; it has not run against a device. The probe ran from an unsandboxed process without a permission prompt; the signed, notarized bundle's behaviour is checked in qualification.

## API

Added with the feature, through the command registry:

| Method | Request | Answer |
| --- | --- | --- |
| `device.list` | — | `{supported, devices: [{device: {id, name, kind: camera or phone}, state: ready, listing, locked or unavailable, part_reads, files?, cameras, hidden?: {count}}]}`; `supported` is false where the platform has no backend |
| `index.refresh` | adds `source: {kind: device, device_id}` | the `index-refresh` job, as a card's |
| `browse.view` | adds the source `{kind: device, device_id}` | as a card's |
| `pick.plan` | — | each event's `removable` entries gain `kind: card or device`, `bytes` (the picks' bytes, each RAW file's paired JPEG with it), `with_copy_bytes` (those of the picks counted in `with_copy`, which `use_copies` does not copy again) and `copy_to` (the folders the copies would fill, by the capture day the index knows; empty on a host with no originals folder) |
| `pick.develop` | adds `copy_to_originals?` | each developed entry gains `copied_to?`, the copy's path |
| `preferences.read`, `preferences.set` | `originals_folder` | as any preference |

`pick.develop` refuses picks on a device or removable volume up front (`conflict`, whose data names the first card or device with uncovered picks: `{volume_id, label, kind, count, with_copy, bytes, with_copy_bytes}`, counting only the uncovered ones) unless `copy_to_originals` is set, `use_copies` covers them, or, for a card only, `confirm_removable` is set. Device picks have no `confirm_removable`. For a card's pick the order is: a copy in an indexed folder that proves to hold its bytes (`use_copies`), then the card itself (`confirm_removable`), then a copy in the originals folder (`copy_to_originals`); so a request with both `confirm_removable` and `copy_to_originals` leaves a card's picks on the card and copies a device's. A host with no originals folder (no `originals_folder` stored and no default) answers `not-ready` when a pick is to be copied. A device pick's `path`, in a request's targets and in the report's `developed` and `failed` entries, is its locator's stored form. Previews and regions of device files are read through `preview.read` and `preview.region` by item, unchanged.

## Performance

Provisional targets for the M4 with the X100VI, measured after the feature is complete and recorded with their scope in [performance](../specs/performance.md); none is claimed until then:

| Journey | Target |
| --- | --- |
| Pressing Browse on a listed device | The first screen of the grid within 1 s, drawn from the listing and thumbnails |
| Sharp grid cells, headers and events for the whole device | Reported, per 1,000 files |
| Stepping the loupe with the look-ahead warm | As a file's |
| A cold loupe frame, a RAF and a JPEG | Reported |
| Copying on Develop | Reported in MB/s beside the device's raw read rate |
| A Develop drag while a device is being read | No worse than beside a card's preview backlog |

The UI thread never waits on a device, device queues and the spool are bounded, and passed frames' reads are cancelled, as the [performance rules](../engineering/performance-rules.md) require.

## Scope

**In:** cameras and phones over USB on macOS as Select sources; listing, headers, previews, the loupe and focus check over the connection; picks; the originals folder and copying on Develop from devices and cards, verified; the API above; the flag.

**Later, each by its own decision:** Linux and Windows backends; files appearing live while a camera shoots; tethered capture and camera control; network and wireless cameras; HEIC and video; copying everything from a device; a second copy as backup; renaming files on copy; deleting from a device.

**Not in scope:** anything that writes to, deletes from or sends control commands to a camera, phone or card.

## Acceptance

- With the flag on, a connected X100VI appears in Select within seconds, browses with events, moments and RAW+JPEG pairs, steps in the loupe, checks focus at 100%, and Develop N copies the picks to the originals folder and opens Develop on the first copy. Unplugging at any point loses nothing and blocks nothing.
- Every copy's bytes equal its source's by SHA-256, no existing file is ever replaced, and the device and card are byte-for-byte and listing-for-listing unchanged after every journey.
- Develop from a card copies by default and still offers leaving the photographs on the card.
- Every gesture is the request an independent JSON client sends, compared in tests.
- The lanes pass their unit tests over the scripted device, including a device without part reads, a lock and a disconnect mid-read and mid-copy.
- A missing device or phone leaves its native checks unrun and recorded as such, not passed.
