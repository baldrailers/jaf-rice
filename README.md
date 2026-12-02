# Rice (jaf-rice)

Fine-tune the look of an [oma-rice](https://github.com/baldrailers/oma-rice)
Omarchy desktop, and its command palette, live: a small GTK4 / libadwaita
window (and a CLI) over the settings oma-rice reads. Every change is written
as you make it and shows on the desktop at once; there is no Apply.

It is a companion to oma-rice: the files it edits are oma-rice's (`rice.json`,
the `jaf.*` shell plugins' entries in `shell.json`, `jaf-palette.json`), and
the changes show because oma-rice's Hyprland files and plugins read them. On a
plain Omarchy install it runs and writes the files, but nothing on screen
follows them.

```
jaf-rice [--section windows|bar|edges|rail|palette]     the window (drawers still works)
jaf-rice list [--json]                 every setting, its value, where it's from
jaf-rice get KEY
jaf-rice set KEY VALUE [--machine]
jaf-rice reset KEY [--machine]
```

## Sections

| Section | What | File |
| --- | --- | --- |
| Windows | accent glow (size, strength), border spin (speed, on battery), dim, group tab height, grid themes' brackets | `rice.json` |
| Window shape | for the current theme: corners (round, square, two or four cut), corner size, border style (solid, dots, dashes, brackets), width, spacing, bracket length, shadow style (theme, none, hard, halftone), offset, halftone size. Defaults are the theme's own `window-shape.json`; a reset puts it back. Needs omarchy-config's `jaf-window-shape`, which bakes them into Hyprland's shaders | `rice.json` `windowShape.<theme>` |
| Bar & frame | bar edge now and by default, joined frame (always / rail / off), background (opaque / glassy / none) and glass opacity, auto-hide, islands; frame width and corners | `shell.json` (default edge: `rice.json`) |
| Edges & corners | what each screen edge and corner does (dashboard, session, overview, notifications, apps strip, glance at the widgets, palette, quick settings, power, system menu, apps, widgets, lock, a command, or nothing) and the commands; the same zones on a zen workspace (`auto`: the bar's edge peeks the bar) and a zen toggle; dashboard and session drawer on/off; hover and close delays, hot corner size, edge spans, dashboard width; open either drawer | `shell.json` (jaf.frame) |
| Rail | stats on the rail, app icons per workspace, rail clock, which widgets show on the rail | `shell.json` (bar layout) |
| Palette | web search, rows, icon tint, preview font, project folders, aliases, your commands, sources on/off and their settings | `extensions/jaf-palette.json` |

All files are under `~/.config/omarchy`.

- **rice.json** holds the window look. Its `windows` block is shared;
  `machines.<hostname>.windows` overrides it on one machine (the header's
  scope menu, or `--machine`). After a change Rice runs
  `hyprctl eval 'jaf_rice_apply()'`, which looknfeel.lua defines, a moment
  after the last change so dragging a value doesn't fire it every step.
  `bar.position` (and `machines.<host>.bar.position`) is the edge
  oma-rice's install.sh puts the bar on.
- **shell.json** is written the way the shell writes it (two-space JSON, key
  order kept), so an untouched file round-trips byte for byte and a change is
  a one-line diff. A new key goes where `jq -S` would put it when the object's
  keys are already sorted (Omarchy's own tools write the file that way). The
  shell reloads it on its own. The bar background goes through
  `omarchy-bar background`, which also turns Hyprland's blur behind the bar on
  or off (and reloads Hyprland); without omarchy-bar, or when editing a config
  tree other than `$HOME/.config` (omarchy-bar only edits that one), Rice
  writes `.bar.background` itself and drops the older `.bar.transparent`.
  `JAF_RICE_OMARCHY_BAR` points at another omarchy-bar (empty: none).
- **jaf-palette.json** is JSONC full of comments. Rice edits it through a
  syntax tree (jsonc-parser), key by key and list element by element, so every
  comment stays where it was. The palette reloads it on save.

Writes go to a temporary file renamed over the original, since the shell
watches these files. Ctrl+Z (or the header's undo) steps back through
changes. The reset arrow beside a row puts back the default (for a window-look
value in "This machine" scope, it drops the machine's override). Lists, maps
and commands have none: their entries are yours.

The window takes its colours from the Omarchy theme (`~/.config/gtk-4.0/gtk.css`,
reloaded on a theme switch, as jaf-widgets does). When it comes back to the
front it re-reads the files, so a change made elsewhere (the bar-edge widget,
a hand edit) shows.

## Keys (CLI)

Window look: `windows.glow`, `windows.glowRange`, `windows.glowStrength`,
`windows.spin`, `windows.spinSeconds`, `windows.spinOnBattery`, `windows.dim`,
`windows.tabHeight`, `windows.gridHideBorder`.
Bar and frame: `bar.position`, `bar.defaultEdge`, `bar.fused` (`always`, `rail`, `off`; stored as `true`, `"rail"`, `false`), `bar.background` (`opaque`, `glassy`, `none`), `bar.glassOpacity`, `bar.autoHide`,
`bar.islands`, `frame.width`, `frame.radius` (`auto` follows the theme).
Edges and corners: `zones.top`, `zones.bottom`, `zones.left`, `zones.right`,
`zones.top-left`, `zones.top-right`, `zones.bottom-left`, `zones.bottom-right`,
`zones.commands` (JSON, zone to command), `zen.all` (every workspace zen; rice.json, per machine too), `zen.ownWorkspace` (one app per workspace), `zen.apps` (apps that make their workspace zen), `zen.top` ... `zen.bottom-right` (`auto`, any zone action, `bar`, or `bar-dashboard`), `drawers.dashboard`, `drawers.session`,
`drawers.hoverDelay`, `drawers.closeDelay`, `drawers.hotCorner`, `drawers.topSpan`,
`drawers.edgeSpan`, `drawers.dashboardWidth`. Rail: `rail.metrics`,
`rail.workspaceIcons`, `rail.clockFormat`, `rail.show.<widget-id>`. Palette:
`palette.webSearch`, `palette.maxVisibleRows`, `palette.iconTint`,
`palette.previewFontSize`, `palette.projectRoots`,
`palette.machineProjectRoots`, `palette.aliases`, `palette.commands`,
`palette.provider.<id>.enabled`, `palette.provider.<id>.settings`.

Lists take `a, b, c` or JSON; maps, commands and settings take JSON. Numbers
are clamped to their range.

```bash
jaf-rice set windows.glowRange 24
jaf-rice set windows.dim 0.2 --machine      # this machine only
jaf-rice set rail.metrics CPU,RAM,TEMP
jaf-rice set palette.provider.emoji.enabled false
jaf-rice reset windows.dim --machine
```

## Build and install

```bash
git clone https://github.com/baldrailers/jaf-rice
cd jaf-rice
./install.sh              # cargo build --release, then ~/.local/bin/jaf-rice
./install.sh --to HOST    # also copy the binary over ssh to a machine without Rust
```

Building needs Rust (`sudo pacman -S rust`, or rustup) and the gtk4 and
libadwaita development files, which Arch ships in the `gtk4` and `libadwaita`
packages Omarchy already has. Running it needs only gtk4 and libadwaita.

Open it with SUPER + ALT + R or "Rice settings" in the command palette
(oma-rice binds both), or run `jaf-rice`. It floats, centred, so the desktop
it changes stays in view.

`cargo test` covers the file handling: shell.json round-trips unchanged and
changes as one line, JSONC edits keep every comment (including inside the
command list), rice.json scope and merging, rail flags, clamping and parsing.
`cargo clippy -- -D warnings` is clean.

## Licence

MIT, see [LICENSE](LICENSE).
