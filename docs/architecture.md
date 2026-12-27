# Architecture

How the workspace is split, which way the crates depend on each other, and the rules that keep
it that way. [CONTRIBUTING.md](../CONTRIBUTING.md) has the ground rules for the code itself, and
[design.md](design.md) the design rules: which token, component and motion goes with which role.

## Crates

| Crate | What it holds | Depends on |
| --- | --- | --- |
| `arke-formats` | File formats Arke reads: Office Open XML, Markdown, EXIF, text encodings, highlighting, design files' thumbnails | nothing of Arke |
| `arke-channel` | The channels threads talk over, under the name `flume`: that crate's, compiled once instead of for each type of message | nothing of Arke |
| `arke-lang` | The one list of Arke's languages: each one's own name, the system locales it stands for, how its menus put access keys, its plural forms (app, platform and xtask) | nothing of Arke |
| `arke-notes` | The changeset format and the changelogs (app and xtask) | nothing of Arke |
| `arke-core` | The directory model, sorting, filtering, the index, archives, `wide()` | formats |
| `arke-extension-api` | Lockstep data model and service traits between the extension host and bundled extension libraries; no GPUI | nothing of Arke |
| `arkex-plugin-archiver-metadata` | Archive extension manifest, locale resources and target matchers used by the normal application process | core, extension-api; lang for test coverage |
| `arkex-plugin-archiver` | Bundled archive previewer library; owns its window composition, search, code pages, extraction and ZIP update policy | core, extension-api, archiver-metadata |
| `arke-lang` | Supported language metadata and locale matching | nothing of Arke |
| `arke-remote` | SFTP, WebDAV, FTP, SMB and portable devices behind the `Fs` trait | core |
| `arke-ui` | The design system and GPUI widgets: theme, icons, motion, text input, popups | core |
| `arke-platform` | What the app asks of the operating system, behind neutral types | core, remote |
| `arke-indexd` | The optional search service (Windows: MFT/USN; Linux: fanotify; macOS: visible-home metadata and a process-scoped FSEvents change journal) | core |
| `arke-video` | What Arke and its video host share: the protocol, the host's loop, and on Linux the frames' shared memory and the socket that hands it over | nothing of Arke |
| `arke-app` | The app: windows, tabs, panes, settings, and the glue to the platform layer | all of the above |
| `arke-video-host` | `arkex-video-host`, Linux's video host: plays Quick Look's videos with GStreamer, and reads videos' details and thumbnails where the desktop has no tool for them | video |

`arke-app` is a library (`arke_app`); `arkex.exe` is a `main.rs` that calls `arke_app::run`, so
tests and benchmarks use the same code.

Dependencies only point down the table. Nothing depends on `arke-app`, and only `arke-app` and
`arke-ui` depend on GPUI. Cargo rejects dependency cycles; `node tools/check-architecture.mjs`
checks the allowed internal dependencies and GPUI ownership, including dev, build, optional and
target-specific declarations. New workspace members need an explicit boundary in that check.
`arke-video-host` is a separate program, installed beside `arkex` on Linux as `arkex-video-host`:
it alone links GStreamer, so ArkeX starts where GStreamer is not installed
(`crates/app/src/video_host.rs`).

Bundled extensions are lockstep dynamic libraries loaded only by the internal `arkex`
extension-host mode; the normal application process never calls the loader and reads only
compiled metadata crates. The host owns generic window, image, drag, job and modal-progress
mechanics, while each extension owns its labels, layout, target claims and domain behavior.

The generation-2 extension interface adds generic prompts, multiple selection, native clipboard
and opening requests. Host commands and imports are serialized; replies carry request identities
and are discarded after their owner closes. Session resources and worker joins outlive neither
the library guard nor the auxiliary host process.

The archive extension uses the shared detected `ArchiveTree`, extraction and transactional ZIP
change engine. Ordinary archive opening waits for persisted settings: Open archives as folders
selects the main browser; otherwise an enabled extension opens its independent window, falling
back to the browser when disabled. Explicit Open with keeps
external application intent; explicit archive locations and Open as folder keep navigation intent.
The integration API reveals ordinary files in their parent instead of executing them.
ZIP deletion/replacement has no undo; reversible additions and moves use the shared inverse
changes. A cut within one extension window becomes an atomic archive move after matching clipboard
ownership. External cut inputs are imported as copies after confirmation. Materialized resources
stay in the host-supplied cache after closing so external consumers can finish reading them.

GPUI and its Windows platform are patched copies of the crates.io packages in `third_party/`;
the changes are kept as patch files there, and `cargo xtask gpui-patches check` compares the
copies with them ([third_party/README.md](../third_party/README.md)).

## The platform layer

Everything that calls the operating system lives in `arke-platform`, one module per system
(`arke_platform::windows`, `arke_platform::macos` and `arke_platform::linux`). Its root modules (`types`,
`error`, `paths`, `http`, `takeover`, `tray`, `menu_handler`) hold the neutral types every
system shares.

The app sees the platform through `crates/app/src/platform.rs`:

- `crate::shell::Shell` is the boundary for operations tests replace with a fake, including file
  operations, menus and places. `platform::SystemShell` selects `WinShell` from
  `crates/app/src/platform/windows.rs` or `MacShell` from `crates/app/src/platform/macos/shell.rs`
  or `SystemShell` from `crates/app/src/platform/linux/shell.rs` at compile time. The unported
  Shell implementation serves the remaining targets.
- `platform::sys`, plain functions for system queries tests don't replace, with the same
  signatures on every system.
- Facades (`takeover`, `tray`, `http`, `context_menu`) for the larger pieces.

When the platform needs something of the app (a setting, translated words, the version), the app
passes it in. The text users see for a platform error is the app's: `PlatformError` converts to
`ShellError`, whose messages are in the app's locales.

Code that only exists on Windows by nature (the uninstaller, the legacy tools, the menu and
thumbnail host processes that keep shell extensions and decoders out of Arke) is declared under
`#[cfg(windows)]` and may call `arke_platform::windows` directly. Everything else goes through the
facades, so a port adds modules instead of editing shared code.

On systems Arke isn't ported to, the facades take stand-ins by the same names from
`crates/app/src/platform/unported.rs`: they find nothing, do nothing, or fail as unsupported, so
the app builds there and shared code can't come to depend on Windows unnoticed. A port replaces
them with a module of its own.

The title bar and frame Arke draws go through `arke_ui::chrome`: an element marks itself as a drag
area or a caption button with `caption_area`, which on Windows answers the system's hit test.
Linux drives its custom decorations from mouse events; `resize_frame` supplies resize edges.
macOS keeps its native window controls and the AppKit integration in its own platform modules.

`arke_ui::platform::macos::material` owns native frame and popup backing views. Application
integration requests the configured material through `arke_ui::chrome`; the adapter applies
the accessibility fallback and publishes semantic material state for theme tokens. Popup
geometry supplies both window and panel bounds, so native glass excludes transparent shadow
margins. Shared menu renderers choose a semantic menu surface and contain no AppKit handling.

The macOS search daemon and app share `arke_core::fs::macos::home_index_fs`. This filesystem view
owns visible-home filtering, so the service does not depend on the higher-level platform crate.
It excludes directories with a `.noindex` suffix or a regular `.noindex` marker file. Marker
and suffix changes reconcile the affected parent through the existing watch events. Marker
checks do not read contents, follow marker symlinks, or probe cloud placeholders and mount
boundaries. Ordinary browsing and compression use the original filesystem view.
`RealFs` uses the macOS filesystem backend's public `getattrlistbulk` reader on APFS, including
native flags, Finder visibility, POSIX mode and allocation. Other filesystems retain ordinary
traversal. Batches are read lazily; iterator errors preserve incomplete-listing semantics and
dropping the iterator closes its directory descriptor. Scalar Finder metadata uses `getattrlist`,
without opening child directories or requiring extended-attribute reads during passive browsing.
`arke-indexd::macos` owns same-user IPC and change replay. SMAppService registration lives in
`arke_platform::macos::index_service`, and app glue coordinates the opt-in controls. A daemon
restart or lost watcher coverage invalidates the process-scoped cursor and requires rebuilding;
it does not promise persistent FSEvents history or indexing beyond the user's accessible home.

## Where a path is

A `PathBuf` in Arke is a path on this PC's file system, the address of a folder on a server or a
phone (`sftp://me@host/docs`), or a place in an archive (`archive://C:/docs/pack.zip!/photos`,
`arke_core::archive_path`). Only the first kind means anything to the system. Code that reads a
path itself, takes it apart, or hands it to Windows, another program, the search index or the
integration API asks `arke_core::site` first:

- `off_disk(path)`: it isn't on the file system. Cheap enough for every row.
- `site_of(path)`: which kind it is, to handle each; a `match` on it leaves none out.
- `arke_core::remote::is_remote(path)`: it is on a server. Only where that is the question, such as
  signing in: its "no" doesn't mean the disk.

`RoutingFs` (arke-remote) sends what is read to the disk, the server or the archive code, and
`RemoteShell` (the app) lets only paths on the disk through to the system. People see a place in an
archive as a path through the archive file (`arke_core::path::shown`).

## Shared helpers

Use these instead of writing another copy:

- `arke_core::wide(s)`: a NUL-terminated UTF-16 string for the Windows API.
- `arke_platform::spawn_thread(name, f)`: a named background thread whose spawn failure is logged.
- `arke_platform::paths`: Arke's folders under `%APPDATA%` and `%LOCALAPPDATA%` (the XDG config,
  state and cache folders on Linux; the user's Library folders on macOS).

## Components

`arke_ui::components` holds the controls every page draws the same way: `Button` (outlined,
accent, quiet, subtle, danger; row and dialog sizes), `IconButton` (20, 24, 26 and 32 px),
`Toggle` (a toolbar button that stays pressed), `Switch`, `Checkbox`, `Link`, `Card` (a settings
or Properties card), `MenuRow`, `Dropdown` with its `DropdownOption`s (the list a select opens),
`Dialog` (the veil and the panel, with Tab kept inside and its fade in and out) and its
`DialogButtons`, `Segmented` (a segmented control's track, with `segment` for each choice) and
`Keycap`, plus the frames text boxes sit in (`field_frame`, `search_frame`). What each looks like
and when to use it is in [design.md](design.md). Each is a GPUI `RenderOnce` built from explicit inputs (its text, icon, state and
handlers): it reads no app state or settings, takes its sizes and colors from the theme, and
reports its role, name and state to screen readers. New UI uses them instead of writing a local
copy; when a control needs a look none of them has, add it as a variant there. `into_div()` hands
back the drawn `div` for what only the app adds (a tooltip below a toolbar button, the toolbar's
keys).

Their states come from the theme's state tokens, never from opacity: under Mica and Acrylic a
faded control lets the desktop show through. A filled control takes `accent_hover` and
`accent_pressed` (or the danger color's) and turns `fill_disabled` with `text_on_disabled` when
it can't be used; the others take `wash` under the pointer and `wash_strong` while pressed, and
`text_disabled` when they can't be used. A control with the keyboard focus shows `focus_ring`.

## Rendering

- `render` draws. It doesn't talk to the system, write files, or build a copy of the state only
  to compare it with the last frame's. To find out whether something changed, compare a revision
  counter (`Selection::revision`, the listing's generation and version) or the fields in place.
- State that a view shows is changed through methods that call `cx.notify()`.
- Lists that can be long are shared (`Arc<[T]>`, `Rc<[T]>`) or borrowed, not cloned per frame.

## What checks this

- **Dependency check** (`tools/check-architecture.mjs`, run in CI): the allowed internal edges
  and GPUI ownership above, plus target tables for direct Apple/Windows SDK dependencies.
  It uses offline Cargo metadata without building dependencies, includes dev/build/optional
  declarations and recognizes original package names behind aliases. It does not prove that
  a target predicate or native API call is semantically correct.
- **Cargo:** dependency cycles and access to undeclared dependencies.
- **Lints** (workspace `Cargo.toml`, `clippy.toml`): every `unsafe` block does one operation and
  has a `// SAFETY:` comment; modules are `foo.rs` beside `foo/` (no `mod.rs`); std's locks are
  disallowed in favor of `parking_lot`.
- **Source checks** (`crates/app/src/tests/source_checks.rs`): shared app, UI and extension
  code (including nested crates under `crates/extensions/*`) names neither Windows nor Apple SDK
  crates nor `platform::{windows,macos}`; no `#[path]`; no other copy of `wide()`; nothing starts
  PowerShell but "Open in Terminal"; what asks whether a path is on a server is listed with its
  reason, and `RemoteShell` asks where each path is; UI text comes from the locales; colors and
  sizes come from the theme; controls come from the components (a function named like a control draws one, or
  is on the list of those that stay local, with its reason); no source names one particular
  third-party program.
- **CI:** the portable crates (`arke-channel`, `arke-core`, `arke-formats`, `arke-lang`, `arke-notes`, `arke-remote`,
  `arke-platform`, and `arke-ui` with GPUI's Linux platform) and the app are also checked on
  Linux, so Windows-only code can't slip into shared code unnoticed. Linux runs the native
  preview platform adapter; the portable crates, video host and app
  are linted and tested there. Other unsupported targets use the stand-ins in
  `platform/unported.rs` and require `ARKE_UNPORTED=1` for an app compile check.
  The macOS workflow builds the native app bundle and runs the browsing, path and settings tests.

## POSIX operations

`arke_platform::posix` owns local clock conversion on Linux and macOS. The app presents those values through `platform::posix` and the existing Shell methods. Local filename validation belongs to `arke_core::path`. Native service registration, filesystem visibility, peer credentials and window ownership stay in the corresponding target modules. The index daemon shares typed protocol exchanges through `proto` while each client verifies its own endpoint and peer.

Custom-command templates and the macOS launcher share literal POSIX word quoting through this
boundary. No shell expands the generated arguments. Unsupported non-Unicode paths fail before
launch or UTF-8 list-file creation. Executables use the requested working directory and an owned
background waiter; application handoff reports Launch Services acceptance separately from merely
starting its helper.

Native volume maintenance uses the neutral `arke_platform::disk_tools` identity, action and
error contracts through Shell. macOS owns diskutil plist conversion and Disk Utility launch;
Linux owns UDisks2 properties, capability queries, authorization and desktop manager discovery.
Properties lazily reads a background snapshot on entering Disk Tools. Direct actions and inline
feedback share that pane; the system manager opens directly. Properties retains the selected
identity after unmount and revalidates it before every operation. Display filesystem labels are
normalized inside the owning native adapters; capability checks retain native identifiers.
Optional typed volume details carry native access, encryption, device and snapshot facts.
Validated storage accounting distinguishes selected usage, free space and shared-container
remainder. The UI renders these cached values as a volume overview; fixed tools/results remain
outside the information scroller. Other filesystems use ordinary accounting, and unsupported
native fields remain absent. This capability is independent of Windows Format/Cleanup.
Native copy optimizations remain in the existing file operation engines and staging lifecycle.

Drive places carry semantic storage media collected off the UI thread. macOS resolves optical
media and SD transports through the verified mounted device's IOKit ancestry; virtual optical
images also require an optical filesystem. Unidentified devices keep the generic disk icon.
Media discovery stops at the device's transport and does not run the seek/physical-disk scan.
A bounded cache uses the live IOMedia registry ID, never a reusable BSD name or mount path;
failed probes remain retryable and virtual media is mapped against the current filesystem.
The sidebar, Home, pinned rail and drive picker share the same icon mapping and theme layers.

## macOS portable devices

`platform::macos::portable` owns USB MTP/PTP discovery, device identity, ImageCaptureCore session
translation and native USB sessions. It tries direct USB first. An exclusive-access refusal
triggers verified current-user camera-service release and one immediate USB retry before the
ImageCaptureCore fallback; other opening failures go straight to the fallback. It implements `remote::mtp::Portable`; the shared
remote hub routes explicit mutations and asks the owning adapter for preview eligibility.
The app renders cached device lists and rejects results from older scan generations.
ImageCaptureCore framework state stays on the main thread; blocking protocol calls, uploads,
downloads and decoding stay on background callers. Thumbnail requests reuse framework-supplied
`ICCameraFile` objects when available, otherwise send GetThumb; they do not start another browser
or media catalog, and do not query `mediaFiles` while opening or handling catalog-ready callbacks.
Device image previews keep the first image's layout shape through the final
resolution update so their details do not move. One serialized client owns bounded
transactions and staged publication. Existing Windows WPD and Linux GVfs adapters retain their
mutation defaults. [MTP acceptance](macos-development.md#mtp-acceptance) documents limits.

Multi-step macOS portable operations capture their original attachments before I/O, and adapters
validate that identity in the same session as each read or mutation, including cleanup and rollback.
Read-only capability answers remain cached across unchanged discovery scans and notify dependent
menus when they change. Unknown portable access is conservative; AFC is always read-only.

`portable::Devices` combines the USB MTP/PTP adapter with an independent iPhone photo adapter.
`macos::iphone` verifies USB usbmuxd identity and lockdown ProductType, then uses idevice's
standard AFC service with the existing system pairing. iPhones are excluded from MTP opening
and camera-service takeover. An independent usbmuxd listener refreshes portable places on USB
attachment/removal and after its initial handshake; it reconnects after service interruptions.
Discovery reports each device's protocol: iPhone photos use `afc://`, Android PTP uses `ptp://`,
and MTP devices retain `mtp://`. Native USB discovery reads bounded Microsoft OS compatible-ID
descriptors without claiming an interface or opening a photo session. Explicit MTP/PTP IDs take
precedence over interface strings; absent optional metadata retains the legacy MTP route rather
than inferring PTP from the shared USB class. Confirmed protocols are cached by attachment
identity and USB fingerprint. PTP keys have a reserved namespace, so mode changes cannot reuse
an MTP URL or session even when a vendor retains the same USB product ID. The shared portable
facade rejects protocol/identity mismatches and reuses the same navigation and preview components;
transport selection stays inside the macOS facade. AFC exposes only DCIM folders and image files, rejects
symlinks/path traversal and defaults every mutation to read-only. Request-scoped connections
are dropped on timeout/cancellation, and device attachment identity is checked before returning
results. Reads have explicit byte budgets, exact-length checks and post-read metadata validation.
Protocol tracing is suppressed on the AFC runtime because it can include pairing keys/photo bytes.
HEIC/HEIF previews request a bounded local cache source through a portable-adapter policy; shared
app code passes that source to the platform image decoder. Thumbnail work visits requested files
and uses the existing cache, without recursively scanning the photo library.

`Fs::search_listing_only` restricts portable-device searches to the pane's existing complete
listing. Search never enumerates device descendants or reads their content. Local global-index
scope excludes device URLs; ordinary SFTP, WebDAV and SMB filename traversal is unchanged.
Native macOS file promises own only the Finder protocol and background file coordination.
The app supplies cancellable copies through existing remote transfers and publishes complete
same-volume staging items exclusively. Private source locators are routed only between windows
of the same process; external applications receive promises rather than fake local file URLs.

## macOS native file handoff and system SMB

The macOS network adapter mounts explicitly requested SMB shares through NetFS, separately
from the application-managed SMB transport. Shell exposes the capability and returns an actual
mounted path. The existing SMB form selects system mounting with one switch; native mounts
navigate through the ordinary filesystem adapter. Volume ejection revalidates UUID or live
network source/fsid/device/inode identity and uses non-forced system unmounting.

The GPUI macOS adapter starts incoming file promises inside the native accepted-drop callback.
Prewarmed private staging avoids filesystem operations on the UI thread. Callback leases keep
staging alive after consumer cancellation; the app copies completed items through its normal
virtual-drop conflict/undo/remote-upload pipeline. Outbound providers cover all remote schemes
and mixed selections, use content UTIs and a bounded shared worker queue. Operation-center
ownership survives disappearance of the originating Explorer.

General deferred clipboard files use a different native protocol. A dedicated child mode owns
NSPasteboardItemDataProvider and synchronous pasteboard IPC. A private Unix socket authenticates
the child/parent PID and transfers bounded path descriptors and item indices, without remote
credentials. The app's background server materializes an owned cache file only when requested,
then the child supplies a real file URL. Internal pastes retain original remote locators and
cut semantics through RemoteShell. The helper exits when ownership, its channel or its parent
ends. Completed path-based exports remain in the staged cache so external readers can finish.
NSFilePromiseReceiver receipt is never invoked from an ordinary clipboard paste.

## macOS filename search

`core/index/search/macos.rs` owns Trigram candidate selection for eligible exact filename queries, using the matcher's Unicode forms and the existing pinyin spellings. `IndexService` prepares the cache on its background worker before installing a snapshot. Candidates pass through the existing scorer, node filters, ranking and overlay handling. Broad, fuzzy and unsupported expressions retain the ordinary scan. Candidate state belongs to one immutable name pool and is rebuilt after loading, merging or refreshing; it does not change the persisted index format. The module and cache field compile only on macOS. Windows and Linux retain their existing search implementation.
