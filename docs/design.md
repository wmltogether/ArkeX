# Design rules

How Arke looks and behaves, as the code has it. The values live in `arke_ui::theme`
(`crates/ui/src/theme.rs`) and `arke_ui::motion`; the controls in `arke_ui::components`. This page
says which token or component goes with which role, so a new page looks like the others without
reading them. [architecture.md](architecture.md#components) says how the components are built;
the source checks (`crates/app/src/tests/source_checks.rs`) keep literal colors and sizes, and
local copies of the controls, out of the app.

## Tokens by role

Never a literal color, radius or font size outside `theme.rs`: every size goes through the
interface scale (`scaled_px`), and every color through the light and dark palettes.

### Color

| Role | Token |
| --- | --- |
| Body text | `text` |
| Secondary text: dates, sizes, details, a menu row's detail | `text_muted` |
| Tertiary text: captions, hints, column headers, shortcut hints, empty states' icons | `text_subtle` |
| A control that can't be used (no fill of its own) | `text_disabled` |
| Hairlines: dividers, a card's and a text box's edge at rest | `line` |
| Lines that must be seen: an outlined button, an unchecked check box | `line_strong` |
| The list's and tree's keyboard cursor, a focused text box's edge | `signal_line` |
| Accent: selection, primary buttons, a chosen option's check, links, progress | `signal`, with `on_signal` on it |
| Destructive: a danger button, error text (always with an icon) | `danger`, `danger_surface` behind a warning box |
| Under the pointer | `wash` |
| Pressed; the row the arrow keys are on; a toggle that is on | `wash_strong` |
| Filled controls' states | `accent_hover`, `accent_pressed` (`danger_hover`, `danger_pressed`), `fill_disabled` with `text_on_disabled` |
| Surfaces | `frame` (the window), `paper` (the list's sheet), `card`, `surface` (a focused text box), `overlay` (anything floating), `veil` (behind a dialog), `scrim` (behind the palette and Quick Look) |

States are colors, never opacity: under Mica and Acrylic a faded control lets the desktop show
through. Opacity dims only a section of Settings that applies while another setting is on, an item
that is cut, and a hidden picture on the photo wall.

How an item looks (its name, icon, arrow, badges and dimming) is decided in one place for every
view, `explorer/view/decor.rs`; a view only places the parts.

On macOS, native regular Liquid Glass backs the frame when available. Separate context-menu
windows use clear native glass with a translucent theme tint (50% in light mode, 10% in dark
mode). The light surface stays pale without replacing the native blur with an opaque fill.
Before macOS 26 they use AppKit's active Menu material with a vibrant appearance.
Native glass inherits its window's AppKit appearance. Menu panels use their parent window as
their appearance source so changes also reach open menus. AppKit resolves the native glass
effect from the system appearance. The application supplies its light/dark override and
uses the system's accessibility preferences for its material fallback.
Chrome uses a protective theme scrim over Liquid Glass (40% light, 55% dark), including custom
tints. Older frosted materials keep the stronger backing (75% light, 85% dark). Search uses
its own 75%/85% surface; focused input stays opaque. Text/icons keep normal opacity.
The fixed scrim limits how much a change in the native glass is visible in the chrome.
Menu material
stops at the panel edge, leaving its shadow margin clear. Content sheets, inline dialogs and
focused editing fields keep their ordinary surfaces.
Native popup menus use the AppKit window shadow; GPUI drop shadows fill the interior behind a
surface and would darken a translucent menu.
Solid appearance and Reduce Transparency use opaque fills; older macOS keeps its frosted frame
and active frosted menus. Native material code lives in the UI platform adapter, not in shared
rendering or duplicated application/menu implementations.

macOS menu hover and keyboard selection use the theme's accent wash, not a solid system accent.
Only the background color is translucent; text and icons keep their normal opacity. Small
shortcut labels use theme ink for contrast over native material. Open panels refresh their
material when the appearance changes, including when their bounds stay the same. Other targets
retain their menu state colors.

The macOS Properties window uses fixed inspector pages: General (including timestamps),
Permissions and Space, plus Disk Tools when the volume supports them. These are a segmented
control inside one window, independent of the file manager's document tabs. They cannot be
closed, reordered or detached. The selected segment has a raised, stronger face and semibold
text; inset vertical separators separate the other segments. The translucent GPUI control sits
over the window's existing native material; it does not embed an AppKit segmented control.
Solid appearance and Reduce Transparency retain the opaque segmented palette. Switching pages
preserves permission drafts, with Apply and Reset on the Permissions page only.
General facts and timestamps share one card in a single column, including at wide window sizes.
Cards and rows fit their contents instead of stretching to equal column heights. The default
macOS inspector width is 680 points, with 36-point minimum fact rows and a 72-point hero icon
area. Width is constrained to 620–800 points at the current interface scale; restored widths
above the limit are clamped, and AppKit enforces the maximum during interactive resizing.
macOS file date values follow the active application language, as their labels do. Foundation
retains compatible native regional overrides; a different requested language uses that locale's
formats. Formatter/text caches include the requested locale and expire on native locale changes.
Changing ArkeX's language refreshes already-open Properties, date columns and previews.

Native directory packages retain their filesystem directory identity but use macOS package
classification for opening, previews and Properties. General shows available bundle metadata
and executable architectures. Package size is the existing recursive logical file total;
allocated space is shown separately where available. Neither includes application data outside
the package, and allocated totals do not promise exclusive APFS physical usage.

Popup windows borrow shared entities through `set_borrowed_entity_owner`. A menu-only frame must
not force a repaint of the entire file window to restore event routing. Real shared-state changes
still invalidate both windows. Quick-action label measurements are cached until the labels or
appearance change, with at least 12 px side padding and 8 px between adjacent hit targets.

### Size

- **Spacing:** `s_2` to `s_32`, multiples of 4 from `s_4`.
- **Heights:** `h_ctl` (32: dialog buttons, text boxes, the top bar's icon buttons), `h_ctl_md`
  (30: menu and dropdown rows, segments, filter buttons), `h_ctl_sm` (26: settings and bar
  buttons, toggles), `h_ctl_xs` (24: subtle buttons, 24 px icon buttons). List rows are `h_row`
  (32), or `h_row_compact`, `h_row_tight` and `h_row_comfortable` with the density.
- **Radii:** controls up to 24 px take `r_4`; controls from 26 to 32 px, rows, menu rows and
  cards take `r_8`; floating surfaces (menus, dropdown lists, flyouts, dialogs, toasts) take
  `r_12`. Inner corners follow the outer ones: outer less padding is inner (a menu's `r_12` less
  its `menu_inset` is its rows' `r_8`; a segmented track's `r_8` less `s_2` is its segments' 6 px).
  Pills and progress bars are `R_FULL`.
- **Icons:** `icon_sm` (12), `icon` (16), `icon_lg` (20: title icons), `icon_empty` (32: empty
  states), `icon_hero` (96: Quick Look's previews of what can't be shown).

### Type

Text takes its role, not a size (`theme::type_*`):

| Role | Function | Look |
| --- | --- | --- |
| Page title (Home, Settings, What's new) | `type_page_title` | 24 semibold |
| Window or hero title (Properties, About) | `type_window_title` | 20 semibold |
| Dialog title | `type_dialog_title` | 15 semibold |
| Page section (Home's groups) | `type_page_section` | 15 semibold |
| Nav group (sidebar sections, the list's group headers) | `type_nav_group` | 14 semibold |
| Card heading (Settings, Properties) | `type_card_heading` | 13 semibold, muted |
| Panel label (the search panel, onboarding, the saved workspaces) | `type_panel_label` | 12 semibold, muted |
| Dense body (Properties' labels, corner cards) | `type_dense` | 13 |
| Caption or hint | `type_caption` | 12, subtle |
| Detail beside something | `type_detail` | 12, muted |
| Monospace (a fingerprint, a log) | `type_mono` | `mono_font()` (the system's; Cascadia Mono on Windows), 12 |

Body text is 14 (`fs_14`): list names, menu items, settings rows' titles, dialog text. `fs_11`
is only for tiny marks beside other text (counts, sort numbers, an access key). Emphasis is
`FW_STRONG` (semibold).

### Elevation

| Surface | Shadow |
| --- | --- |
| Raised paper (the list sheet, Home, Settings) | `elev_2` |
| Menus and dropdown lists | `elev_menu` |
| Tooltips | `elev_tooltip` |
| Toasts, corner cards, popovers, drag previews | `elev_float` |
| Dialogs, flyouts, the palette, Quick Look | `elev_3` |

## Components

Each is in `arke_ui::components`. A look none of them has is added there as a variant, not drawn
in the module that needs it.

| Component | Sizes | States |
| --- | --- | --- |
| `Button` | Small (26, 12 px text), Regular (32, 14 px text); Subtle is always 24 | Primary and Danger filled; Standard and DangerOutline outlined in `line_strong` or `danger`; Subtle, Quiet and QuietDanger without a fill until hovered. Hover `wash` (filled: `accent_hover`), pressed `wash_strong` (`accent_pressed`), disabled gray |
| `IconButton` | Small 20 (12 px icon), Compact 24, Medium 26, Large 32 (16 px icons) | Hover `wash_strong` (quiet: `wash`, icon lights up), pressed `wash_strong` with the icon in the text color, `selected` stays pressed, disabled `text_disabled` |
| `Toggle` | 26 high | On: `wash_strong` and the text color; off: subtle icon, `wash` under the pointer |
| `Switch` | 40 by 20, 14 px thumb | On: accent track; off: `wash_strong` track, `line_strong` edge; disabled gray; the thumb slides over `FAST` |
| `Checkbox` | 16 px box, `r_4` | Unchecked: `line_strong` edge; checked or mixed: accent fill; disabled gray |
| `Link` | the text around it | `signal`, underlined under the pointer |
| `Segmented` and `segment` | the caller's height | The chosen segment raised (`segment_thumb`, `elev_thumb`), in the regular weight |
| `MenuRow` | 30 (`h_ctl_md`), inset `menu_inset`, `r_8` | Hover `wash`, the arrow keys' row and pressed `wash_strong`; a check in a command menu is muted |
| `dropdown_button`, `Dropdown` and `DropdownOption` | button 32, at least 148 wide; rows as `MenuRow` | Button outlined in `line_strong`, `wash_strong` while its list is open; the chosen option checked in the accent and bold, one that changes nothing now `text_disabled` |
| `Card` | rows `s_16` by `s_12` | A heading (card heading role) and description over a box on `card` with a hairline |
| `Chip` | 20 px, 12 px text | Static status text with optional icon; neutral, information, positive or caution ink on an opaque tinted background; wraps between chips and never takes keyboard focus |
| `Meter` | 24 px | Continuous proportional fills with square internal joins, no padding or gaps, and rounding only at the outer frame; a readable legend supplies values and meaning |
| `Keycap` | 12 px text | `wash_strong` block, muted text |
| `field_frame`, `search_frame` | 32 | Rest: `wash` and `line` (a search box hides its line until something is typed); focused: `surface` and `signal_line` |
| `Dialog`, `DialogButtons` | 420 or 520 wide | See below |

In a settings row the title keeps at least a third of the width. The control gives way past that: a
dropdown's or a button's text ends in "…", chips and a second control go onto another line.

Text controls with nothing beside them to say what they act on (a settings row's View) are read
with the row's title (`Button::in_row`). Every icon-only button has a tooltip and a screen reader
name.

## Dialogs

`Dialog`: a `veil` over the window that takes every press, and centered on it a panel on
`overlay`, `r_12`, `elev_3`, `dialog_pad` (20) around and `dialog_gap` (12) between its parts. Its
width is `dialog_w` (420) for a question or a single field, `dialog_w_wide` (520) for a form or a
list. The title is the dialog title role; a muted message under it says what it asks; the body
text is 14 px.

The buttons (`DialogButtons`) sit at the bottom right, 8 px further down than the dialog's gap:
**Cancel, then the action**, the action filled in the accent (or the danger color when it
deletes or removes) and named with its verb ("Move to Recycle Bin", "Connect"), never "OK" when
a verb says more. Something else for the user to do goes at the left (a link to another way of
signing in). Both buttons are Tab stops with the focus ring; Tab and Shift+Tab go round the
dialog's controls and never leave it. A confirmation opens with the keyboard on its action, and
Left and Right move like Tab, as in File Explorer. Enter presses the dialog's action, or the
button the keyboard is on; Esc cancels, and so does a press on the veil unless the choices made
in the dialog are worth keeping (the conflict dialog).

A dialog with no second action, such as a progress dialog whose only control is Cancel, uses
`DialogButtons::single`. Its outlined button keeps the same bottom spacing, dialog size, Tab
stop and keyboard ring as the two-button row.

An error in a dialog is an `error_line`: 12 px danger text after an icon.

## Menus, dropdowns and flyouts

- **Menus and dropdown lists:** `overlay`, `r_12`, `elev_menu`, no border, `menu_inset` above
  and below, at least `menu_min_w` wide. Rows are 30 px, inset `menu_inset`, `r_8`, no gaps; a
  hairline separates groups.
- **Checks:** in a dropdown (one choice of several) the chosen option has the accent check and
  is bold; in a command menu (a setting turned on or off) the check is muted.
- **Flyouts** (view, sort and search options, the operation center): `overlay`, `r_12`,
  `elev_3`, `s_8` padding. The search panel is a form and keeps `s_16`.

## Tooltips

One tooltip (`workspace::tooltip`, and `tooltip_below`): `overlay`, `r_8`, `elev_tooltip`, 12
px text, `s_8` by `s_4` padding, wrapping past `tooltip_max_w`. It shows after GPUI's delay and
fades in over `MENU`.

- **Buttons in a horizontal bar** (the top bar, the sidebar's headers, a flyout's row, Quick
  Look's title and zoom): below the button, `tooltip_gap` (8) under it.
- **Everything else** (rows, items, vertical rails): at the pointer, `POINTER_CLEARANCE` (20)
  below it, past the arrow.

## Motion

| Token | Time | For |
| --- | --- | --- |
| `FAST` | 120 ms | A control changing state in place: a switch's thumb, a chevron turning |
| `MENU` | 80 ms | A menu, submenu, dropdown list or tooltip appearing: a fade where it is |
| `BASE` | 180 ms | A surface entering or moving: flyouts (with `NUDGE`), dialogs (a fade with the veil), toasts, Quick Look and the preview pane (`SLIDE_LG`), the palette (`SLIDE`) |
| `EXIT` | 120 ms | A dismissed surface leaving |
| `FLASH` | 1600 ms | A one-off highlight fading out |

Entering eases out; leaving fades linearly. Choosing something (a menu command, a dialog's
action) closes at once; dismissing (Esc, a press outside, Cancel) fades out over `EXIT`, the
surface kept as a `motion::Leaving` ghost that takes no input while the real state is already
closed. Menus and dropdown lists don't move. Nothing that should be instant is animated: folder
and tab switches, list navigation, selection, typing, scrolling, hover and press. With Windows'
animation effects off, nothing moves.

## Focus

- **Controls** (buttons, toggles, switches, segments, links, a flyout's rows) show the focus
  ring (`theme::focus_ring`: 2 px inside the edge, in the text color) while they have the
  keyboard. A panel that keeps the focus in its own box and moves a cursor over its controls
  (the search panel) draws the same ring on the cursor's control.
- **The list's and tree's cursor** and a **focused text box** use `signal_line`.
- Pages are keyboard-reachable through `keynav` (`KeyStop::key_stop`); dialogs keep Tab inside.

## Empty states

A list or a panel with nothing to show: centered, a 32 px icon (`icon_empty`) in `text_subtle`
(a folder in its own colors), the title at 15 px muted, a hint at 12 px subtle, and what to do
next as buttons under it. Quick Look's previews of what can't be shown keep the hero size.

## Drag previews

What follows the pointer in a drag is `overlay` with `elev_float` and no border. The favorite
dragged out of the sidebar keeps the frame's color, as it morphs from a row.

## Copy

- **Sentence case** everywhere: "Move to Recycle Bin", "Open in new tab".
- **An ellipsis** ("…", never "...") only on a command that asks for more before it acts
  ("Open with…", "Map network drive…"); not on one that acts at once or opens a page.
- **Recoverable or not:** an action that can be undone does it at once and offers Undo in a
  toast; one that can't be undone asks first, in a dialog whose action names what happens.
- **Dialog buttons:** Cancel, then the action, named with a verb.
- **Errors** say what happened and what to do, in the danger color only with an icon.
- **Every string** comes from `crates/app/locales/*.yml`, in every language there.
