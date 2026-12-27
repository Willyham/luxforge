# Connected cameras and copying on Develop

Status: decided and authorized; implementation in progress. The [task plan](../../tasks/library/connected-cameras.json) carries the work. This design covers a camera or phone connected by cable as a source in Select, Develop copying picks from a camera or card to a folder on disk, and copying everything on a camera to a folder without the catalog. It extends the [catalog](catalog.md), whose rules stand wherever this design does not say otherwise.

## Why

A camera connected by USB does not mount as a volume. It speaks PTP, a protocol that lists objects and hands over their bytes, and Select's sources are the mounted volumes with a `DCIM` folder. So a Fujifilm X100VI on a cable is invisible to Luxforge while the same card in a reader is a card. Most current cameras behave this way, and so does every phone ([benefit for all photographers](../decisions.md#owner-workflow-priorities)).

A camera's files have no path, so the catalog cannot point at them as it points at a card's. That forces the storage question the catalog left open ([P8](catalog.md#proposals)): Develop copies the picks to disk. Once that exists, a card's picks should use it too, because a catalog that points at a card loses its originals when the card is formatted.

## Decisions

Made by the owner on 2026-12-12, recorded in [decisions](../decisions.md#connected-cameras):

- **Browse in place, copy only the picks.** A connected camera is browsed, organized and picked from where it is, as a card is. Develop N copies the picked files to disk, verifies them, and the catalog points at the copies. Develop copies nothing else.
- **Everything, when asked.** Copy all to folder… copies every file on the camera into a folder chosen each time, in the camera's own layout, without adding anything to the catalog.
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

- **The source.** The sources panel's **Cards** section becomes **Cameras and cards**. A connected device is a row named as the device names itself ("X100VI", "Anna's iPhone"), with how many photographs it holds once listed. Connecting one while Select is open shows the card notice ("X100VI connected", "Nothing is copied or changed", **Not now**, **Copy all to folder…**, **Browse**).
- **Browsing** is a card's: the same grid, grouping into days, cameras and moments, RAW+JPEG pairs, loupe, focus check, compare and picks. The grid draws at once from the listing, soft thumbnails first, and sharpens as previews are read.
- **A locked phone** is a row that says so ("Unlock Anna's iPhone and trust this Mac"; a locked camera "X100VI is locked"), cannot be pressed, and becomes browsable when the platform reports it unlocked. Nothing is retried on a timer.
- **Disconnecting** leaves the device's row out of the section. A view of it stays on screen from the index and its cached previews, marked offline as an unmounted volume's folder is, and its status line begins "X100VI disconnected"; picks stay picked and Develop reports them offline. Reconnecting the same device reconciles by signature: unchanged files keep their rows, picks and previews.

How the desktop shows it:

- **Asking.** The desktop reads `device.list` only while the launch's `sources.devices` flag is on and the platform has a device backend; otherwise it never sends it and the section holds the cards alone, under its new heading. It reads it in the same owner task as `card.list`, `volume.list` and `index.folders`: when Select is shown, when a listing begins or ends on the activity board, and when the event sync reads the index lane's own `index-watch` event, which the owner announces as a device connects, locks, unlocks or leaves. Nothing polls.
- **Rows.** A camera is drawn with the camera icon; a phone with the card's, as the icon set has no phone. The row's count is the last listing's photographs. While it is being listed it says "listing…" and is pressed as a card is; an unavailable device is dimmed and not pressable; a device that answers no part reads says "reading whole files". Pressing a row, or the notice's **Browse**, sends `index.refresh` then `browse.view` with `{kind: device, device_id}`; the notice offers Browse only while the device is ready or listing.
- **The view.** Its title is the device's own name, kept after it leaves; its summary adds "reading whole files" for a device without part reads and, when the listing hid anything, "1,240 other items not shown (video and formats Luxforge does not read)".
- **Info** places a device's file by the device's name and its folder on it ("X100VI › DCIM/100_FUJI"), never the stored locator, and offers no action on a path.
- **Nothing on the device changes.** Luxforge never deletes, renames, locks or writes anything on a camera, phone or card, and offers no "delete after copying".

### Developing picks

Develop N's confirmation gains one sentence per camera or card in the picks, in place of today's removable-media sentence:

- For a camera: "18 photographs will be copied from X100VI to Pictures › Luxforge (1.4 GB)."
- For a card: the same, with **Leave them on the card** beneath, which is today's behaviour (the catalog points at the card).
- Picks whose bytes are already in an indexed folder still offer **Use the copies in indexed folders**, on by default, and those are not copied again.

How the desktop words and sends it:

- The count, the card's label and the bytes are `pick.plan`'s, per card or device across the plan's events; the destination is the originals folder its `copy_to` names, shown by its parent's name and its own ("Pictures › Luxforge"); bytes are decimal ("1.4 GB", "820 MB").
- With the copies used, the sentence counts only the picks without one. The plan's bytes are every pick's, so the figure is then said as the most: "12 photographs will be copied from NIKON Z 8 to Pictures › Luxforge (up to 1.4 GB, the size of all 18). The other 6 have copies in indexed folders, used once the fingerprints match." With every pick covered, the copies are said and any that does not match is copied.
- **Leave them on the card** is one choice under the sentences, "…on the cards" for several, off by default; chosen, each card's sentence is today's ("18 picks are on NIKON Z 8. They are developed from it, and the catalog points at it."). It is offered only while every removable pick is on a card: a device's picks have no `confirm_removable`, and one request cannot leave a card's picks and copy a device's.
- Develop sends `copy_to_originals: true` unless Leave them on the card is chosen, then `confirm_removable: true` for the picks developed from the card, as before; `use_copies` as before. A plan with no `copy_to` (no originals folder on the host) keeps today's sentence and request, and a device's picks then say to choose a folder in Settings › General.
- The footer says "Nothing on the card changes." ("…on the camera…" for devices alone) while copying, and "The files stay where they are." otherwise.
- Picks a device could not give because it left during the Develop (`source-unavailable` on a device's file) are said once per device in the status line: "X100VI was disconnected; 3 photographs were not copied and are still picked".
- A Develop that fails with too little room or an unwritable folder says so in the status line with the error's figures and folder: "Develop failed: copying needs 1.4 GB and ~/Pictures/Luxforge has 820 MB free · nothing was copied", "Develop failed: cannot write to /Volumes/Photos/Originals · nothing was copied; choose another folder in Settings › General".

Develop then, for each such pick, copies the file, verifies the copy and develops the copy. The photograph's original is the copy; the camera or card is not referenced afterwards. A batch's progress counts copying ("Copying 3 of 18"): while the job's phase is `copying`, Develop N and the status bar's job read the job's own message from the activity board.

- **The copy.** The source is read once, chunk by chunk, while its SHA-256 is computed; that read is the one Develop already holds a file in memory for, and the destination is known only once its header gives the capture day. The bytes are then written to a temporary file (`.<name>.<uuid>.luxforge-partial`) in the dated folder in 1 MiB chunks, cancellable between them, flushed to disk, given the source's modification time, read back and compared with that hash. The temporary file is renamed into place without replacing anything (`renamex_np` with `RENAME_EXCL` on macOS, `renameat2` with `RENAME_NOREPLACE` on Linux, `MoveFileExW` without replace on Windows; where the file system refuses those, a hard link then removing the temporary name, which also never replaces) only once the file has been interpreted, so a file that cannot be developed leaves no copy. A copy that does not verify is deleted and the pick fails with `read-error` and stays picked. The fingerprint computed during the read is the catalog's, so the file is hashed once.
- **The source.** The copy reads a source through one abstraction: a name, a length, a modification time and a reader. A card's file is a file source; a device's file is another, read over its connection by the port's ranged reads of at most 4 MiB at normal priority (above background headers, below the previews on screen), one range held at a time, on the develop lane's worker, which waits on each answer looking at the job's cancel, so a cancel stops it between ranges. Its length and modification time are the index's, from the device's listing; a read that ends before that length is refused as a changed file. A device without part reads (as its ready notification says, or as its first range answers) is read whole instead, slower: each pick's file is fetched through [the spool](#reading-from-a-device) at normal priority, or taken from it without asking the device when the spool holds it already, and read from the spooled file while it is held, keeping the device file's name and listed modification time for the copy. The spool does not flush; the durable copy is still the copy engine's, written and verified from the bytes it hashed. A file larger than the spool's bound is refused as the spool refuses it.
- **Devices in a Develop.** The devices a Develop reads are those connected and ready as its job starts, taken from the port's registry without asking them anything. A pick on a device that is not, or that disconnects or locks while it is read, fails `source-unavailable` and stays picked; once one read finds its device gone, the job's later picks on it fail at once without asking it again. A disconnect during a whole-file fetch fails the pick the same way and leaves no partial file in the originals folder or the spool; a cancel withdraws the fetch. Nothing is ever sent to a device but listings, reads and, for a device without part reads, whole-file fetches.
- **Where.** `<originals>/<YYYY>/<YYYY-MM-DD>/<name>` by the camera-local capture day the file's header records, or `<originals>/Undated/<name>`. The JPEG of a RAW+JPEG pair whose RAW file is picked is copied into the RAW file's folder in the same pick, under its own name rule; the catalog develops the RAW file, and a pair's JPEG that fails to copy fails the pick.
- **Names.** A file already at the destination with the same name, or one of its suffixed names, and the same bytes (length, then SHA-256) is used as it is. One with the same name and other bytes is never overwritten: the copy takes the next free suffix (`DSCF0001-2.RAF`).
- **Room.** Before the first copy the originals folder is made and a probe file written and removed in it, then the bytes of every pick that may be copied, pairs' JPEGs included and copies already there not discounted, are compared with its volume's free space; too little fails the Develop with `resource-limit`, naming both figures (`copy_bytes`, `available_bytes`, `folder`), and nothing is copied. An originals folder that cannot be created or written fails it with `read-error`, the file-access refusal, naming the folder. Both are checked on the library lane's worker as the job starts, so the job, not the request, fails. With no chosen folder and no Pictures folder known to the host, `copy_to_originals` is refused with `not-ready`.
- **Precedence.** `use_copies` wins for the picks a verified copy in an indexed folder covers, which are not copied; `copy_to_originals` wins over `confirm_removable` for the rest.
- **Cancel and failure.** A cancelled or failed Develop keeps what it committed, as now. A partial temporary file is deleted; a completed copy whose batch did not commit stays on disk and the next Develop finds it by name and bytes.
- **Undo.** Undoing a Develop sends its photographs back and picks the source files again, as now: a camera's file is picked again by its locator. The copies stay on disk: Luxforge deletes no photograph file. Developing again reuses them; since reuse is by name and bytes, a camera's file is read again to fingerprint it, and nothing is written. Sending back a photograph copied from a camera picks its copy on disk, as any photograph's file.
- **In the catalog.** A card's or a camera's file whose copy is a photograph in the catalog is marked "In the catalog" in the grid: a file under one of the index's card or device roots that no photograph names is matched to a photograph not in Removed with its file name (ignoring case), its length and its capture instant (or both undated), from columns the catalog already has, in one statement over the distinct names a view reads. A copy that took a suffix does not match.
- **Opening one file** from a card (Open, a drop, `--open`) still develops it where it is, since the person named that file.

### Copying everything to a folder

**Copy all to folder…** copies everything on a connected camera or phone into a folder on disk and adds nothing to the catalog. It is in Select's title bar while the device is the source shown and can be read, and in its connection notice. It opens the native folder dialog, then sends `device.sync`, the request any client sends. The device need not have been browsed: the job waits for its listing.

- **What.** Every file the device's own listing reports, photographs, videos and other files alike, but names starting with a dot. Items the grid does not show are copied too.
- **Only some.** With rows selected in the device's view the title bar's button is **Copy N selected to folder…** and copies them; with none selected and a filter applied it is the same button over what the filter shows, so filtering the view to RAW copies the RAW files. The selection wins over the filter, N counts the grid's photographs (a RAW+JPEG pair is one), and a filter that shows nothing disables the button. The connection notice always offers everything.
- **How the request says so.** `targets` names listed files of that device: `{kind: selection}` and `{kind: view}`, resolved on the owner from the caller's view as the request arrives, or `{kind: files, file_ids}`, copied exactly. A selection's or view's RAW file brings its pair's JPEG, by the pairing Develop uses, whatever else the filter leaves out, unless the filter's `kinds` keeps RAW alone; a JPEG brings nothing. A view also copies the duplicates in other folders its rows stand for; a selection copies its rows' own files. Everything below holds for the narrowed set too, whose files the job's counts are of, and one the device no longer holds is a failure in the result.
- **Where.** The folder chosen each time, never the originals folder unless it is chosen. Each file keeps the device's own place under it: `<folder>/DCIM/100_FUJI/DSCF0001.RAF`. A listed path that would leave the folder is refused.
- **Again.** A file already at its place with the listed length is skipped without reading the device, so copying again brings only what is new, and carries on after a disconnect or a cancel. Anything else at that place is a conflict: it is left as it is and reported, and the rest carry on.
- **The copy.** Ranges of at most 4 MiB at background priority, behind previews and headers, one held at a time, on a thread of the job's own. Each goes to a hidden temporary file in its folder, is flushed, given the device's modification time, read back, compared by SHA-256 with the bytes the device sent, and renamed without replacing anything, by Develop's copy engine. A device without part reads downloads each file whole straight to the temporary file; there is no stream to hash, so it is held to the listed length alone.
- **Room.** The bytes to be copied are compared with the volume's free space before the first copy; too little fails the job with `resource-limit` and nothing is copied. A folder that cannot be made or written refuses the request.
- **Ending early.** A disconnect, a lock, a full volume or a volume taken out ends the job `ready` with what it copied, `stopped` saying why and `not_copied` how many files were not. A cancel ends it `cancelled`. The copies already in place stay; no temporary file does.
- **One per device.** The same folder and files answer the job already running; another folder, or other files, are refused with `conflict`.
- **The catalog.** No photograph, row of the index or pick changes, and nothing on the device does. A folder inside an indexed folder is indexed by its watcher as any files that appear there are.
- **What it says.** While it runs the title bar shows "Copying 120 of 2,587 to Backup" with **Cancel** in place of the button, over any source when no other device is shown; the count is of the files that need copying. The status bar and the Performance section show it as other long-running work. Its end leaves a notice over the centre until it is dismissed: "2,587 files copied to Backup", with "12 already there · 3 not copied" when there are any, why it stopped, and the first conflict and the first failure by name.

### Settings

General gains **Copy photographs from cameras and cards to**, a folder chooser showing the current folder. It is the `originals_folder` preference: stored only when chosen, an absolute path, `~/Pictures/Luxforge` otherwise, taking effect at the next Develop. Changing it moves nothing. The default comes from the host's Pictures folder, which the desktop and `luxforge-json` give and tests and evidence runs do not, so they never touch the person's Pictures folder; `preferences.read` answers the effective folder, null when there is none. The row shows that folder ("No folder chosen" when there is none), **Choose Folder…**, the native folder dialog opened off the update loop in the nearest existing folder of the current one, and **Use Default**, which sends `null`, while it shows a folder other than the default.

## Model

### Devices

A connected device is a volume of kind `device` to the index: its identifier is derived from the platform's persistent device identifier, its label is the device's name, it is removable and it has no mount point. A device file is named by a **device locator**, the device's identifier and the object's path on it (`DCIM/100_FUJI/DSCF0001.RAF`), and its signature is its length and file dates.

- **A locator is never a path.** A file's place is a path on disk or a device locator, distinct types wherever the index, views, the preview lane and picks carry it; everything that reads a file on disk takes its path through one check that refuses a locator, so no filesystem call can receive one. Both are stored as text in the same columns: a locator as `device:<id>/<path>` (the identifier's 32 hex digits, then the object's `/`-separated path), which no absolute path on any platform can be, parsed back at one boundary. Index format 8 stores a device's files in the `files` table under that text, its root as a `roots` row of kind `device` at `device:<id>`, online while the device is connected and ready and offline otherwise; device files carry no inode, their modification date as `modified_ns` and their creation date as `born_ns`.
- **No catalog format change.** A pick on a device file is stored in the catalog's existing `picks` columns, its path the locator's text, its volume the device's: `volume-device-<id>`, recorded in `volumes` with the device's name, removable and an empty mount point. `volume.list` leaves device volumes out. Photographs never name a device, because Develop copies first.
- **The flag.** The `sources.devices` launch flag, off by default, gates the feature: off, nothing starts a device port or thread and `device.list` answers `supported` with no devices. The host hands the core what starts its port (`HostConfig::devices`): the desktop the platform's, whose main thread serves the main dispatch queue; `luxforge-json` and tests none, or a test the scripted port. The owner starts it as a card would be listed: when the index lane starts or a client asks `device.list`, `volume.list` or `card.list`.
- **Listing.** A device connected or ready is listed as an `index-refresh` job no request made, as a card mounted is; `index.refresh` of `{kind: device, device_id}` refreshes it, `source-unavailable` while it is not connected, locked or not ready. Its report adds `hidden` (the items of kinds the index does not list) and, for a device without part reads, `headers_pending` with the reason; `device.list` answers the last listing's `files` and `hidden`. A disconnect, lock or `Resync` marks the device's root offline or online from the notification and wakes the clients; a listing a disconnect interrupts ends `source-unavailable` keeping what it committed. A connected device's files join events as a mounted card's do.
- **Planning device picks.** `pick.plan` places a device's picks into events as a card's are, from the index's rows of the device's folders, with a removable entry of `kind: device` per event and device (its `volume_id` the device's volume, its `label` the device's name); picks on a device that is not connected are the plan's `offline` picks, outside the removable entries. A Develop's report names a device's pick by its locator text. A device's previews answer `source-unavailable` until the preview lane reads devices.

### Reading from a device

A new crate, `luxforge-devices`, holds the platform binding behind one port, as `luxforge-watch` holds the watchers: it depends on no workspace crate and is the only place its FFI lives.

| Port operation | Use |
| --- | --- |
| Devices now, and a notification when one connects, disconnects, locks or unlocks | The sources section and `device.list` |
| List a device's files | The index lane's listing |
| Read a range of a file | Headers, embedded previews |
| A file's thumbnail | The grid's first stage |
| Fetch a whole file to a path, reporting progress, cancellable | Copy on Develop, and the spool |

- **One reader per device.** PTP serves one request at a time, so each device has one thread that owns its session and a bounded priority queue (256 requests) in four priorities the preview lane maps its order onto: urgent (the loupe's look-ahead), high (visible cells), normal, and background (headers, copies). A request answers a pending result at once, or `Busy` when the queue is full; one nobody wants any more (cancelled or dropped) leaves the queue; a running read is not interruptible below one range, so ranges are bounded (4 MiB). A read is answered exactly: shorter only where the file ends, empty at its end, refused past it.
- **Never the UI or owner thread.** No caller waits on a device call: the device's thread does. The owner answers `device.list` from what the device threads last reported, as it answers the volume lists from the survey. On macOS the platform's own calls run on the main thread, as ImageCaptureCore requires (see [macOS](#macos)).
- **Notifications.** The port reports a device connected (with its state: opening or locked), ready (listing complete, with whether it answers part reads), locked, unlocked and disconnected, through one forwarding thread into the caller's bounded channel; a receiver that falls 64 events behind gets one `resync` in their place and reads the device list again.
- **Identity.** A device's identifier is a hash of the platform's persistent identifier for it, so no serial number or platform identifier is shown or logged.
- **Fetching a whole file.** The bytes go to a hidden temporary file beside the destination, by ranged reads (or the platform's download where part reads are missing), and are then linked into place without replacing anything; on failure, disconnect or cancellation the temporary file is removed. A destination that exists is refused. The fetch does not flush: it serves the spool, a cache. Develop's copy, which must be durable and hashed, is written by the develop lane through the core's one flush, from ranged reads or, for a device without part reads, from the spooled file.
- **Headers.** The index lane lists a device as one `index-refresh` job. It writes a row per supported file from the listing alone, then reads each header through ranged reads into the header reader the disk path uses, newest files first. A device whose queue is full (`Busy`) is asked again as the preview lane asks it; still busy after 30 s, the header stays pending for a later listing, never unreadable, and the listing reports `headers_pending` with the reason.
- **Previews.** The grid's thumbnail stage is the device's thumbnail, or the file's own EXIF thumbnail by ranged reads when the device gives none that decodes. The embedded stage and the loupe tier are extracted through ranged reads by the same extraction the disk path uses, over a reader that is a file or a device file: small reads are coalesced into windows of 256 KiB (aligned to 64 KiB, four kept, at most 1 MiB a reader), larger ones go in ranges of at most 4 MiB, and the reader checks the task's cancel before each range. A JPEG original's loupe tier reads the whole file by ranges into memory, within the JPEG byte limit; a whole RAW is never read into memory. Tiers are cached by signature as a file's are, so a frame is read from the device once and stays browsable from the cache after the device leaves.
- **The device worker.** Every device's preview tasks run on one extraction worker of their own (`luxforge-preview-device`), with their own queue in the lane's order, apart from the two disk workers: a slow device never holds up a file on disk, and the devices, which serve one request at a time, have one task's reads waiting on them at most. The lane's look-ahead asks the device at urgent priority, visible cells at high and the rest at background; a region asks at urgent. A task nobody wants is cancelled and stops after the one range the device is answering. A device whose queue is full (`Busy`) is asked again after a cancellable pause, doubling from 5 ms to 200 ms, for at most 30 s; nothing waits or wakes while nothing is asked.
- **The spool.** Work that needs the whole file as a path (the 100% check's development where the embedded preview is not full size, as on every Fujifilm; a RAW with no usable preview) fetches it into `<catalog>.index/devices/spool/`, keyed by the device, the file's path on it and its listed signature, bounded at 2 GiB with least-recently-used eviction that never takes a file in use, and emptied the first time a worker uses it after the lane starts. A file larger than the bound is refused `resource-limit`; a fetch the files in use leave no room for is `not-ready`. A frame the spool holds already is read from there, not from the device. The spool is a cache: nothing in the catalog or the index names it.
- **A camera without part reads.** The port reports the capability. Without it, the grid still draws from thumbnails, and a header or larger preview fetches the whole file through the spool, visible frames first. Each preview task of such a device reads the header its listing left pending from the spooled copy and writes it to the file's row, keeping the listing's place and signature; the view job's end announces it with a new index revision. The rest of the view's files are fetched by the view's background tasks, one at a time. It is slower and says so in the device's row ("reading whole files").
- **Failure.** A device that disconnects, locks or errors mid-read fails that read with `source-unavailable`, which the preview lane does not remember as the file's failure, so the next request after a reconnect reads again; a fetch leaves no partial file. The lanes treat the device as offline from the port's notification, not from a failed read.
- **Testing seam.** The port has a scripted in-memory implementation (files, delays, a missing capability, a lock, a disconnect at a chosen byte) that the unit tier drives the index, preview and develop lanes with. Real hardware is a separate native check and is never a `quick` requirement.

### macOS

ImageCaptureCore, through the pinned `objc2-image-capture-core` bindings, which cover every call used. Devices are browsed locally connected only (no network cameras). Media is requested as original assets, and the framework is told not to fetch thumbnails or metadata for every item on its own. The probe ran from an unsandboxed process without a permission prompt; the signed, notarized bundle's behaviour is checked in qualification.

- **The main thread.** ImageCaptureCore calls its delegates on the main thread and waits for the main thread inside its own calls, so a browser driven from elsewhere never answers while the main thread is busy. Every message to it is therefore sent from a block on the main dispatch queue, and its objects never leave the main thread. Delegate callbacks only copy what they report and hand it on; completion blocks hand their bytes to the device's thread, which is the one that waits. The main thread never waits for a device. The desktop's event loop serves the main queue; a command-line tool runs its work beside a serving main thread (`serve_main_thread`). Each request therefore costs one short block on the UI thread; its share of a frame is measured in qualification.
- **Part reads.** ImageCaptureCore does not report whether a device answers them. A device is taken to until a read is refused as unsupported, after which it reports no part reads.
- **Probe.** `cargo xtask device-probe --output NEW [--compare CARD_DIR] [--timeout SECONDS]` opens a connected device read-only and reports discovery and listing times, files by extension, part reads at several offsets and sizes, thumbnails and capabilities, naming no file and no identifier. With `--compare` it checks sampled ranges against the same card read in a reader. With no device connected it fails.

## API

Added with the feature, through the command registry:

| Method | Request | Answer |
| --- | --- | --- |
| `device.list` | — | `{supported, devices: [{device: {id, name, kind: camera or phone}, state: ready, listing, locked or unavailable, part_reads, files?, cameras, hidden?: {count}}]}`; `supported` is false where the platform has no backend |
| `device.sync` | `device_id`, `folder` (absolute), `targets?` (`{kind: files, file_ids}`, `{kind: selection}` or `{kind: view}`; default everything) | `{job_id, status, deduplicated}`; the `device-sync` job's result is `{device_id, folder, files, copied, skipped, not_copied, conflict_count, conflicts: [path], failed_count, failed: [{path, error}], bytes, stopped?}`, `conflicts` and `failed` naming the first 100 |
| `index.refresh` | adds `source: {kind: device, device_id}` | the `index-refresh` job, as a card's |
| `browse.view` | adds the source `{kind: device, device_id}` | as a card's |
| `pick.plan` | — | each event's `removable` entries gain `kind: card or device`, `bytes` and `copy_to` (the folders the copies would fill) |
| `pick.develop` | adds `copy_to_originals?` | each developed entry gains `copied_to?`, the copy's path |
| `preferences.read`, `preferences.set` | `originals_folder` | as any preference |

`device.sync` is refused with `validation` for a relative folder and for targets that name nothing or a file that is not the device's (by name), `resource-limit` for more than 50,000 targets, `not-ready` while the flag is off, `source-unavailable` for a device not connected or locked, `read-error` for a folder that cannot be made or written, and `conflict` (`job_id`, `folder`) while that device is copied to another folder or other files of it are being copied, and for a selection in a stale view. Its progress is a fraction by bytes and "Copying 120 of 2,587", and `job.cancel` stops it at the next range.

`pick.develop` refuses picks on a device or removable volume up front (`conflict`, with the counts and bytes) unless `copy_to_originals` is set, `use_copies` covers them, or, for a card only, `confirm_removable` is set. Device picks have no `confirm_removable`. Previews and regions of device files are read through `preview.read` and `preview.region` by item, unchanged.

## Performance

Provisional targets for the M4 with the X100VI. The figures measured so far, through the live CLI against a background launch, are recorded with their scope in [performance](../specs/performance.md#connected-cameras-measured-on-the-m4); the rows that need the foreground window are not measured, and no target is claimed until they are:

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

**In:** cameras and phones over USB on macOS as Select sources; listing, headers, previews, the loupe and focus check over the connection; picks; the originals folder and copying on Develop from devices and cards, verified; copying everything on a device to a folder; the API above; the flag.

**Later, each by its own decision:** Linux and Windows backends; files appearing live while a camera shoots; tethered capture and camera control; network and wireless cameras; HEIC and video as photographs; a second copy as backup; renaming files on copy; deleting from a device.

**Not in scope:** anything that writes to, deletes from or sends control commands to a camera, phone or card.

## Acceptance

- With the flag on, a connected X100VI appears in Select within seconds, browses with events, moments and RAW+JPEG pairs, steps in the loupe, checks focus at 100%, and Develop N copies the picks to the originals folder and opens Develop on the first copy. Unplugging at any point loses nothing and blocks nothing.
- Every copy's bytes equal its source's by SHA-256, no existing file is ever replaced, and the device and card are byte-for-byte and listing-for-listing unchanged after every journey.
- Develop from a card copies by default and still offers leaving the photographs on the card.
- Every gesture is the request an independent JSON client sends, compared in tests.
- The lanes pass their unit tests over the scripted device, including a device without part reads, a lock and a disconnect mid-read and mid-copy.
- A missing device or phone leaves its native checks unrun and recorded as such, not passed.
