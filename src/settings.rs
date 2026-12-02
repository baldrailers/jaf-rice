//! The settings registry: every knob jaf-rice knows, where it is stored, and
//! how to read, change and reset it. Both the CLI and the TUI run off this.

#[cfg(test)]
use crate::files::deep_merge;
use crate::files::{JsonFile, JsoncFile, Paths, get_path, remove_path, set_path};
use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::fs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Windows,
    Shape,
    BarFrame,
    Drawers,
    Rail,
    Palette,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Section::Windows,
        Section::Shape,
        Section::BarFrame,
        Section::Drawers,
        Section::Rail,
        Section::Palette,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Section::Windows => "Windows",
            Section::Shape => "Window shape",
            Section::BarFrame => "Bar & frame",
            Section::Drawers => "Edges & corners",
            Section::Rail => "Rail",
            Section::Palette => "Palette",
        }
    }
    pub fn file(self) -> &'static str {
        match self {
            Section::Windows | Section::Shape => "rice.json",
            Section::Palette => "jaf-palette.json",
            _ => "shell.json",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Int {
        min: i64,
        max: i64,
        step: i64,
    },
    Float {
        min: f64,
        max: f64,
        step: f64,
    },
    Choice(Vec<String>),
    Text,
    /// A list of strings.
    List,
    /// A map of string to string.
    Map,
    /// Several of a fixed set of strings.
    Multi(Vec<String>),
    /// Any JSON value, edited as text.
    Json,
    /// The palette's command list.
    Commands,
    /// A palette provider: on/off, with its settings as JSON behind it.
    Provider,
    /// A command to run, not a value.
    Action(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Store {
    /// rice.json: a path under the top level, overridable per machine under
    /// machines.<host>.
    Rice(Vec<String>),
    /// shell.json .bar.<key>
    ShellBar(String),
    /// shell.json .bar.fused: "always" | "rail" | "off" stored as
    /// true | "rail" | false (older files have a plain boolean).
    ShellBarFused,
    /// shell.json .bar.background, set through `omarchy-bar background`
    /// (which also turns Hyprland's blur behind the bar on or off).
    ShellBarBackground,
    /// shell.json .plugins[] entry with this id, then a path inside it.
    ShellPlugin {
        id: String,
        path: Vec<String>,
    },
    /// shell.json .bar.layout widget entry with this id, then a key.
    ShellWidget {
        id: String,
        key: String,
    },
    /// A widget's "rail": false flag (true = shown on the rail).
    RailShow {
        id: String,
    },
    /// rice.json .windowShape.<current theme>.<key>: per-theme overrides of
    /// the window shape (bin/jaf-window-shape in omarchy-config), whose
    /// default is the theme's own window-shape.json.
    Shape(String),
    /// jaf-palette.json top-level path.
    Palette(Vec<String>),
    PaletteProvider(String),
    PaletteProviderSettings(String),
    None,
}

#[derive(Clone, Debug)]
pub struct Setting {
    pub key: String,
    pub section: Section,
    pub label: String,
    pub help: String,
    pub kind: Kind,
    pub store: Store,
    pub default: Value,
    /// Label for a null value ("auto"); None = null isn't allowed.
    pub auto: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    AllMachines,
    ThisMachine,
    File,
}

impl Source {
    pub fn tag(self) -> &'static str {
        match self {
            Source::Default => "default",
            Source::AllMachines => "all",
            Source::ThisMachine => "this machine",
            Source::File => "",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileId {
    Rice,
    Shell,
    Palette,
}

pub const RAIL_METRICS: [&str; 5] = ["CPU", "TEMP", "RAM", "GPU", "GTEMP"];

/// What a hot edge or corner can do (jaf.frame's "zones" map).
pub const ZONE_ACTIONS: [&str; 15] = [
    "none",
    "dashboard",
    "session",
    "overview",
    "notifications",
    "apps",
    "glance",
    "palette",
    "quick-settings",
    "power",
    "system-menu",
    "apps",
    "widgets",
    "lock",
    "command",
];

/// What a zone can do on a zen workspace: "auto" (the bar's edge peeks the
/// bar, the rest as outside zen), any zone action, "bar", or "bar-dashboard"
/// (the bar, then the dashboard if the pointer stays).
pub fn zen_zone_actions() -> Vec<String> {
    std::iter::once("auto")
        .chain(ZONE_ACTIONS)
        .chain(["bar", "bar-dashboard"])
        .map(String::from)
        .collect()
}

/// The frame's zones: id, label, default action.
pub const ZONES: [(&str, &str, &str); 8] = [
    ("top", "Top edge", "dashboard"),
    ("bottom", "Bottom edge", "none"),
    ("left", "Left edge", "none"),
    ("right", "Right edge", "none"),
    ("top-left", "Top-left corner", "none"),
    ("top-right", "Top-right corner", "none"),
    ("bottom-left", "Bottom-left corner", "none"),
    ("bottom-right", "Bottom-right corner", "session"),
];

pub struct Ctx {
    pub paths: Paths,
    pub host: String,
    pub rice: JsonFile,
    pub shell: JsonFile,
    pub palette: JsoncFile,
    /// (id, name) of every palette provider found.
    pub providers: Vec<(String, String)>,
    /// Rice edits go to machines.<host> instead of the top level.
    pub machine_scope: bool,
    /// `omarchy-bar`, to set the bar background with; None writes shell.json
    /// directly. JAF_RICE_OMARCHY_BAR overrides ("" = none), for tests.
    pub bar_cmd: Option<String>,
    /// The current theme and its window shape without your overrides (the
    /// defaults plus the theme's window-shape.json), from
    /// `jaf-window-shape --json`; empty where that isn't installed.
    pub theme: String,
    pub shape_base: Value,
}

/// (theme, window shape without overrides) from `jaf-window-shape --json`.
/// JAF_RICE_SHAPE replaces the command's output, for tests.
pub fn shape_info() -> (String, Value) {
    let out = match std::env::var("JAF_RICE_SHAPE") {
        Ok(v) => v,
        Err(_) => std::process::Command::new("jaf-window-shape")
            .arg("--json")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default(),
    };
    let v: Value = serde_json::from_str(&out).unwrap_or(json!({}));
    let theme = v
        .get("theme")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    (theme, v.get("base").cloned().unwrap_or(json!({})))
}

/// Where `omarchy-bar` is, if anywhere.
pub fn find_bar_cmd() -> Option<String> {
    if let Some(v) = std::env::var_os("JAF_RICE_OMARCHY_BAR") {
        let v = v.to_string_lossy().to_string();
        return if v.is_empty() { None } else { Some(v) };
    }
    std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("omarchy-bar"))
            .find(|f| f.is_file())
            .map(|f| f.to_string_lossy().to_string())
    })
}

/// The bar background as omarchy-bar reads it: .bar.background, else the
/// older .bar.transparent (true = none), else opaque.
pub fn bar_background(shell: &Value) -> String {
    if let Some(b) = get_path(shell, &["bar", "background"]).and_then(Value::as_str) {
        return b.to_string();
    }
    if get_path(shell, &["bar", "transparent"]) == Some(&Value::Bool(true)) {
        "none".into()
    } else {
        "opaque".into()
    }
}

fn s(x: &str) -> String {
    x.to_string()
}
fn path(p: &[&str]) -> Vec<String> {
    p.iter().map(|x| x.to_string()).collect()
}

impl Ctx {
    pub fn load(paths: Paths, host: String) -> Result<Self> {
        let rice = JsonFile::load(paths.rice())?;
        let shell = JsonFile::load(paths.shell())?;
        let palette = JsoncFile::load(paths.palette());
        let providers = discover_providers(&paths);
        let (theme, shape_base) = shape_info();
        // omarchy-bar always edits $HOME/.config/omarchy/shell.json, so only
        // use it when that's the file being edited here.
        let home_shell = std::env::var_os("HOME")
            .map(|h| std::path::PathBuf::from(h).join(".config/omarchy/shell.json"));
        let bar_cmd = if home_shell.as_deref() == Some(paths.shell().as_path()) {
            find_bar_cmd()
        } else {
            None
        };
        Ok(Ctx {
            paths,
            host,
            rice,
            shell,
            palette,
            providers,
            machine_scope: false,
            bar_cmd,
            theme,
            shape_base,
        })
    }

    /// Re-read every file (after something outside changed them).
    pub fn reload(&mut self) -> Result<()> {
        self.rice = JsonFile::load(self.paths.rice())?;
        self.shell = JsonFile::load(self.paths.shell())?;
        self.palette = JsoncFile::load(self.paths.palette());
        self.providers = discover_providers(&self.paths);
        (self.theme, self.shape_base) = shape_info();
        Ok(())
    }

    pub fn registry(&self) -> Vec<Setting> {
        let mut v = Vec::new();
        let mut add = |key: &str, section, label: &str, help: &str, kind, store, default: Value| {
            v.push(Setting {
                key: s(key),
                section,
                label: s(label),
                help: s(help),
                kind,
                store,
                default,
                auto: None,
            })
        };
        use Section::*;
        let int = |min, max, step| Kind::Int { min, max, step };
        let float = |min, max, step| Kind::Float { min, max, step };
        let rice = |p: &[&str]| Store::Rice(path(p));

        // ---- Windows (rice.json, applied with hyprctl eval) ----
        add(
            "windows.glow",
            Windows,
            "Accent glow",
            "Soft accent-coloured glow round the focused window (themes with a shadow of their own keep it).",
            Kind::Bool,
            rice(&["windows", "glow"]),
            json!(true),
        );
        add(
            "windows.glowRange",
            Windows,
            "Glow size",
            "How far the glow spreads, px. Light themes use a little less, as a tinted drop.",
            int(0, 80, 1),
            rice(&["windows", "glowRange"]),
            json!(18),
        );
        add(
            "windows.glowStrength",
            Windows,
            "Glow strength",
            "Glow opacity, 0-1.",
            float(0.0, 1.0, 0.05),
            rice(&["windows", "glowStrength"]),
            json!(0.55),
        );
        add(
            "windows.spin",
            Windows,
            "Border spin",
            "The focused border's gradient turns slowly. It redraws every frame.",
            Kind::Bool,
            rice(&["windows", "spin"]),
            json!(true),
        );
        add(
            "windows.spinSeconds",
            Windows,
            "Spin speed",
            "Seconds per turn of the border gradient.",
            int(1, 60, 1),
            rice(&["windows", "spinSeconds"]),
            json!(5),
        );
        add(
            "windows.spinOnBattery",
            Windows,
            "Spin on battery",
            "Keep the border turning on battery too (it stops by default to save power).",
            Kind::Bool,
            rice(&["windows", "spinOnBattery"]),
            json!(false),
        );
        add(
            "windows.dim",
            Windows,
            "Dim unfocused",
            "How much unfocused windows are dimmed, 0-1. 0 turns it off.",
            float(0.0, 1.0, 0.02),
            rice(&["windows", "dim"]),
            json!(0.12),
        );
        add(
            "windows.tabHeight",
            Windows,
            "Group tab height",
            "Height of the tab strip on window groups (Super+G), px.",
            int(8, 40, 1),
            rice(&["windows", "tabHeight"]),
            json!(16),
        );
        add(
            "windows.gridHideBorder",
            Windows,
            "Grid themes: brackets only",
            "Themes that draw corner brackets round the bar drop the window border for them.",
            Kind::Bool,
            rice(&["windows", "gridHideBorder"]),
            json!(true),
        );

        // ---- Window shape (rice.json .windowShape.<theme>, baked into
        // Hyprland's shaders by jaf-window-shape) ----
        let base = self.shape_base.clone();
        let shape_default = |k: &str, d: Value| base.get(k).cloned().unwrap_or(d);
        let choice = |xs: &[&str]| Kind::Choice(xs.iter().map(|x| s(x)).collect());
        let shape: [(&str, &str, &str, Kind, Value); 9] = [
            (
                "corners",
                "Corners",
                "round; square; cut2 cuts the top-left and bottom-right at 45 degrees and squares the other two; cut4 cuts all four.",
                choice(&["round", "square", "cut2", "cut4"]),
                json!("round"),
            ),
            (
                "size",
                "Corner size",
                "The corner radius, or how far a cut reaches along each edge, px.",
                int(0, 80, 1),
                json!(10),
            ),
            (
                "border",
                "Border style",
                "solid; dots (round dots as wide as the border); dashes; brackets (the border only round the corners).",
                choice(&["solid", "dots", "dashes", "brackets"]),
                json!("solid"),
            ),
            (
                "borderWidth",
                "Border width",
                "px. 0 keeps the theme's. Dots look best at 3 or more.",
                int(0, 16, 1),
                json!(0),
            ),
            (
                "spacing",
                "Dot and dash spacing",
                "Distance from one dot or dash to the next, px. Each edge evens it out so a dot sits on every corner.",
                int(3, 60, 1),
                json!(10),
            ),
            (
                "bracket",
                "Bracket length",
                "How far each corner bracket runs along the edges, px past the corner.",
                int(4, 400, 2),
                json!(40),
            ),
            (
                "shadow",
                "Shadow style",
                "theme (the theme's shadow or the accent glow); none; hard (a solid copy of the window in the accent, offset down and right); halftone (the shadow as print dots).",
                choice(&["theme", "none", "hard", "halftone"]),
                json!("theme"),
            ),
            (
                "shadowOffset",
                "Hard shadow offset",
                "How far the hard shadow sits down and right, px.",
                int(1, 40, 1),
                json!(8),
            ),
            (
                "halftone",
                "Halftone dot size",
                "Distance between halftone dots, px.",
                int(3, 30, 1),
                json!(6),
            ),
        ];
        for (k, label, help, kind, d) in shape {
            add(
                &format!("shape.{k}"),
                Shape,
                label,
                help,
                kind,
                Store::Shape(s(k)),
                shape_default(k, d),
            );
        }

        // ---- Bar & frame ----
        let edges = Kind::Choice(vec![s("top"), s("right"), s("bottom"), s("left")]);
        add(
            "bar.position",
            BarFrame,
            "Bar edge (now)",
            "Where the bar is right now. Applies live; the next install puts back the default edge.",
            edges.clone(),
            Store::ShellBar(s("position")),
            json!("top"),
        );
        add(
            "bar.defaultEdge",
            BarFrame,
            "Bar edge (default)",
            "The edge install.sh puts the bar on (rice.json bar.position). Pick \"This machine\" in the header to set it for this machine only.",
            edges,
            rice(&["bar", "position"]),
            json!("top"),
        );
        add(
            "bar.fused",
            BarFrame,
            "Joined frame",
            "The screen frame and the bar as one piece: always, only as a side rail, or never.",
            Kind::Choice(vec![s("always"), s("rail"), s("off")]),
            Store::ShellBarFused,
            json!("rail"),
        );
        add(
            "bar.background",
            BarFrame,
            "Bar background",
            "opaque: solid; glassy: see-through with blur behind it; none: no background.",
            Kind::Choice(vec![s("opaque"), s("glassy"), s("none")]),
            Store::ShellBarBackground,
            json!("opaque"),
        );
        add(
            "bar.glassOpacity",
            BarFrame,
            "Glass opacity",
            "How solid a glassy bar (and the frame with it) is.",
            Kind::Float {
                min: 0.05,
                max: 0.95,
                step: 0.05,
            },
            Store::ShellBar(s("glassOpacity")),
            json!(0.35),
        );
        add(
            "bar.autoHide",
            BarFrame,
            "Auto-hide",
            "Hide the bar until the pointer reaches its edge.",
            Kind::Bool,
            Store::ShellBar(s("autoHide")),
            json!(false),
        );
        add(
            "bar.islands",
            BarFrame,
            "Islands",
            "Group widgets on pills (top/bottom bars). Off gives one flat strip.",
            Kind::Bool,
            Store::ShellBar(s("islands")),
            json!(true),
        );
        let frame = |p: &[&str]| Store::ShellPlugin {
            id: s("jaf.frame"),
            path: path(p),
        };
        add(
            "frame.width",
            BarFrame,
            "Frame width",
            "Thickness of the frame round the screen, px.",
            int(1, 40, 1),
            frame(&["width"]),
            json!(6),
        );
        add(
            "frame.outline",
            BarFrame,
            "Outline",
            "A border in the accent round the screen (with the frame or in zen) that wraps open drawers.",
            Kind::Bool,
            frame(&["outline"]),
            json!(true),
        );
        add(
            "frame.outlineWidth",
            BarFrame,
            "Outline width",
            "How thick the outline is, px.",
            int(1, 12, 1),
            frame(&["outlineWidth"]),
            json!(4),
        );
        add(
            "frame.outlineGlow",
            BarFrame,
            "Outline glow",
            "A soft glow round the outline (off: one clean line).",
            Kind::Bool,
            frame(&["outlineGlow"]),
            json!(false),
        );
        v.push(Setting {
            key: s("frame.radius"),
            section: BarFrame,
            label: s("Frame corners"),
            help: s("Inside corner radius. auto follows the theme's window rounding (square themes get square corners)."),
            kind: int(0, 40, 1),
            store: frame(&["radius"]),
            default: Value::Null,
            auto: Some("auto"),
        });
        let mut add = |key: &str, section, label: &str, help: &str, kind, store, default: Value| {
            v.push(Setting {
                key: s(key),
                section,
                label: s(label),
                help: s(help),
                kind,
                store,
                default,
                auto: None,
            })
        };

        // ---- Edges & corners (jaf.frame entry) ----
        add(
            "zen.all",
            Drawers,
            "Zen everywhere",
            "Every workspace is zen (Super+Z switches this, for this machine). Super+Shift+Z makes single workspaces the exception.",
            Kind::Bool,
            Store::Rice(vec![s("zen"), s("all")]),
            json!(false),
        );
        add(
            "zen.ambient",
            Drawers,
            "Clock and battery",
            "A faint time and battery pill at the bar's end of a zen screen while the bar is folded away. Click-through.",
            Kind::Bool,
            Store::ShellBar(s("zenAmbient")),
            json!(true),
        );
        add(
            "zen.ownWorkspace",
            Drawers,
            "One app per workspace",
            "In zen, an app opened next to another moves to the next free workspace, so Super+Tab walks through your apps.",
            Kind::Bool,
            Store::Rice(vec![s("zen"), s("ownWorkspace")]),
            json!(true),
        );
        add(
            "zen.apps",
            Drawers,
            "Zen for these apps",
            "Window classes (any part, any case) that make their workspace zen while they're on it, e.g. obsidian, mpv.",
            Kind::List,
            Store::Rice(vec![s("zen"), s("apps")]),
            json!([]),
        );
        for (id, label, _) in ZONES {
            add(
                &format!("zen.{id}"),
                Drawers,
                label,
                "",
                Kind::Choice(zen_zone_actions()),
                frame(&["zenZones", id]),
                json!("auto"),
            );
        }
        for (id, label, default) in ZONES {
            add(
                &format!("zones.{id}"),
                Drawers,
                label,
                if id.contains('-') {
                    "A small square right in the corner."
                } else {
                    "The middle of the edge (see Feel for how much)."
                },
                Kind::Choice(ZONE_ACTIONS.iter().map(|x| s(x)).collect()),
                frame(&["zones", id]),
                json!(default),
            );
        }
        add(
            "zones.commands",
            Drawers,
            "Commands",
            "For zones set to \"command\": zone = shell command, e.g. top-left = omarchy-launch-browser.",
            Kind::Map,
            frame(&["zoneCommands"]),
            json!({}),
        );
        add(
            "drawers.dashboard",
            Drawers,
            "Dashboard",
            "The dashboard drawer (top edge hover, Super+Alt+D).",
            Kind::Bool,
            frame(&["dashboard"]),
            json!(true),
        );
        add(
            "drawers.session",
            Drawers,
            "Session drawer",
            "The session drawer in the bottom-right corner (Super+Ctrl+Escape).",
            Kind::Bool,
            frame(&["session"]),
            json!(true),
        );
        add(
            "drawers.hoverDelay",
            Drawers,
            "Hover delay",
            "How long the pointer rests on an edge or in a corner before it acts, ms.",
            int(0, 2000, 20),
            frame(&["hoverDelay"]),
            json!(160),
        );
        add(
            "drawers.closeDelay",
            Drawers,
            "Close delay",
            "How long after the pointer leaves before a hover-opened drawer closes, ms.",
            int(0, 5000, 50),
            frame(&["closeDelay"]),
            json!(350),
        );
        add(
            "drawers.hotCorner",
            Drawers,
            "Hot corner size",
            "How big each corner's hot square is, px.",
            int(2, 80, 1),
            frame(&["hotCorner"]),
            json!(14),
        );
        add(
            "drawers.topSpan",
            Drawers,
            "Top edge span",
            "How much of the top edge (its middle) is hot, 0.1-1.",
            float(0.1, 1.0, 0.05),
            frame(&["topSpan"]),
            json!(0.5),
        );
        add(
            "drawers.edgeSpan",
            Drawers,
            "Other edges' span",
            "How much of the bottom, left and right edges (their middles) is hot, 0.1-1.",
            float(0.1, 1.0, 0.05),
            frame(&["edgeSpan"]),
            json!(0.5),
        );
        add(
            "drawers.dashboardWidth",
            Drawers,
            "Dashboard width",
            "Widest the dashboard gets, px (it also stays within the screen).",
            int(400, 2400, 20),
            frame(&["dashboardWidth"]),
            json!(880),
        );
        add(
            "zen.toggle",
            Drawers,
            "Zen for this workspace",
            "Toggles zen on the workspace you're on, as an exception (Super+Shift+Z does the same).",
            Kind::Action(vec![s("jaf-zen"), s("here")]),
            Store::None,
            Value::Null,
        );
        add(
            "drawers.openDashboard",
            Drawers,
            "Open the dashboard",
            "Opens it pinned (Esc or a click outside closes it).",
            Kind::Action(vec![
                s("omarchy-shell"),
                s("jaf.frame"),
                s("open"),
                s("dashboard"),
            ]),
            Store::None,
            Value::Null,
        );
        add(
            "drawers.openSession",
            Drawers,
            "Open the session drawer",
            "Opens it pinned.",
            Kind::Action(vec![
                s("omarchy-shell"),
                s("jaf.frame"),
                s("open"),
                s("session"),
            ]),
            Store::None,
            Value::Null,
        );

        // ---- Rail ----
        let widget = |id: &str, key: &str| Store::ShellWidget {
            id: s(id),
            key: s(key),
        };
        add(
            "rail.metrics",
            Rail,
            "Stats on the rail",
            "Which sysmon gauges the rail shows; the rest are in the popout and the dashboard.",
            Kind::Multi(RAIL_METRICS.iter().map(|x| s(x)).collect()),
            widget("jaf.sysmon", "railMetrics"),
            json!(["CPU", "RAM"]),
        );
        add(
            "rail.workspaceIcons",
            Rail,
            "Workspace app icons",
            "App icons per workspace tile on the rail; 0 shows plain pips.",
            int(0, 4, 1),
            widget("jaf.workspaces", "railIcons"),
            json!(2),
        );
        add(
            "rail.clockFormat",
            Rail,
            "Clock on the rail",
            "The rail clock's format (Qt date format, \\n for a new line).",
            Kind::Text,
            widget("jaf.clock", "verticalFormat"),
            json!("HH\nmm"),
        );
        for id in self.layout_ids() {
            add(
                &format!("rail.show.{id}"),
                Rail,
                &widget_name(&id),
                &id,
                Kind::Bool,
                Store::RailShow { id: id.clone() },
                json!(true),
            );
        }

        // ---- Palette (jaf-palette.json) ----
        let pal = |p: &[&str]| Store::Palette(path(p));
        add(
            "palette.webSearch",
            Palette,
            "Web search",
            "Search URL for \"?\" and the last row of every search (the query is appended).",
            Kind::Text,
            pal(&["webSearch"]),
            json!("https://www.google.com/search?q="),
        );
        add(
            "palette.maxVisibleRows",
            Palette,
            "Visible rows",
            "Rows shown before the list scrolls.",
            int(3, 30, 1),
            pal(&["maxVisibleRows"]),
            json!(8),
        );
        add(
            "palette.iconTint",
            Palette,
            "App icon tint",
            "mono: greyscale; accent: the theme's accent; off: the icon theme's own colours.",
            Kind::Choice(vec![s("mono"), s("accent"), s("off")]),
            pal(&["iconTint"]),
            json!("mono"),
        );
        add(
            "palette.previewFontSize",
            Palette,
            "Preview font size",
            "Point size of code and text in the preview pane.",
            int(6, 24, 1),
            pal(&["previewFontSize"]),
            json!(10),
        );
        add(
            "palette.projectRoots",
            Palette,
            "Project folders",
            "Local project folders as shell globs, one per line, on top of git repos found under ~.",
            Kind::List,
            pal(&["projectRoots"]),
            json!(["~/Work/*"]),
        );
        add(
            "palette.machineProjectRoots",
            Palette,
            "herdr project folders",
            "Project folders on each herdr machine: {\"machine\": [\"glob\", ...]}.",
            Kind::Json,
            pal(&["machineProjectRoots"]),
            json!({}),
        );
        add(
            "palette.aliases",
            Palette,
            "Aliases",
            "A word at the start of a search is replaced by its expansion: one \"word = expansion\" per line.",
            Kind::Map,
            pal(&["aliases"]),
            json!({}),
        );
        add(
            "palette.commands",
            Palette,
            "Your commands",
            "Commands listed in the palette: label, command, keywords, description, icon, terminal.",
            Kind::Commands,
            pal(&["commands"]),
            json!([]),
        );
        for (id, name) in &self.providers {
            add(
                &format!("palette.provider.{id}"),
                Palette,
                &format!("Source: {name}"),
                &format!(
                    "Palette source \"{id}\": Space turns it on or off, Enter edits its settings (JSON)."
                ),
                Kind::Provider,
                Store::PaletteProvider(id.clone()),
                json!(true),
            );
        }
        v
    }

    /// Settings reachable from the CLI: the registry plus each provider's
    /// settings as JSON.
    pub fn find(&self, key: &str) -> Option<Setting> {
        let reg = self.registry();
        if let Some(s) = reg.iter().find(|s| s.key == key) {
            return Some(s.clone());
        }
        if let Some(rest) = key.strip_prefix("palette.provider.") {
            if let Some(id) = rest.strip_suffix(".enabled") {
                return reg
                    .into_iter()
                    .find(|s| s.store == Store::PaletteProvider(id.to_string()));
            }
            if let Some(id) = rest.strip_suffix(".settings") {
                return Some(Setting {
                    key: key.to_string(),
                    section: Section::Palette,
                    label: format!("{id} settings"),
                    help: s("The provider's settings, as a JSON object."),
                    kind: Kind::Json,
                    store: Store::PaletteProviderSettings(id.to_string()),
                    default: json!({}),
                    auto: None,
                });
            }
        }
        None
    }

    /// Widget ids in the bar layout, in order (left, center, right).
    pub fn layout_ids(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for sec in ["left", "center", "right"] {
            if let Some(Value::Array(a)) = get_path(&self.shell.value, &["bar", "layout", sec]) {
                for e in a {
                    if let Some(id) = entry_id(e)
                        && !out.contains(&id)
                    {
                        out.push(id);
                    }
                }
            }
        }
        out
    }

    fn rice_path(&self, p: &[String], machine: bool) -> Vec<String> {
        if machine {
            let mut v = vec![s("machines"), self.host.clone()];
            v.extend(p.iter().cloned());
            v
        } else {
            p.to_vec()
        }
    }

    pub fn get(&self, st: &Setting) -> (Value, Source) {
        let found = |v: Option<Value>, src| match v {
            Some(v) => (v, src),
            None => (st.default.clone(), Source::Default),
        };
        match &st.store {
            Store::Rice(p) => {
                let pr: Vec<&str> = p.iter().map(|x| x.as_str()).collect();
                let mp = self.rice_path(p, true);
                let mpr: Vec<&str> = mp.iter().map(|x| x.as_str()).collect();
                if let Some(v) = get_path(&self.rice.value, &mpr) {
                    return (v.clone(), Source::ThisMachine);
                }
                found(
                    get_path(&self.rice.value, &pr).cloned(),
                    Source::AllMachines,
                )
            }
            Store::ShellBar(k) => found(
                get_path(&self.shell.value, &["bar", k]).cloned(),
                Source::File,
            ),
            Store::ShellBarFused => found(
                get_path(&self.shell.value, &["bar", "fused"]).map(|v| match v {
                    Value::Bool(true) => json!("always"),
                    Value::Bool(false) => json!("off"),
                    Value::String(x) if x == "rail" => json!("rail"),
                    _ => st.default.clone(),
                }),
                Source::File,
            ),
            Store::ShellBarBackground => {
                let has = get_path(&self.shell.value, &["bar", "background"]).is_some()
                    || get_path(&self.shell.value, &["bar", "transparent"]).is_some();
                (
                    json!(bar_background(&self.shell.value)),
                    if has { Source::File } else { Source::Default },
                )
            }
            Store::ShellPlugin { id, path } => {
                let pr: Vec<&str> = path.iter().map(|x| x.as_str()).collect();
                found(
                    self.plugin_entry(id)
                        .and_then(|e| get_path(e, &pr))
                        .cloned(),
                    Source::File,
                )
            }
            Store::ShellWidget { id, key } => found(
                self.widget_entry(id)
                    .and_then(|e| e.get(key.as_str()))
                    .cloned(),
                Source::File,
            ),
            Store::RailShow { id } => {
                let hidden = self
                    .widget_entry(id)
                    .and_then(|e| e.get("rail"))
                    .map(|v| v == &Value::Bool(false))
                    .unwrap_or(false);
                (
                    Value::Bool(!hidden),
                    if hidden {
                        Source::File
                    } else {
                        Source::Default
                    },
                )
            }
            Store::Shape(k) => found(
                get_path(&self.rice.value, &["windowShape", &self.theme, k]).cloned(),
                Source::File,
            ),
            Store::Palette(p) => {
                let pr: Vec<&str> = p.iter().map(|x| x.as_str()).collect();
                found(get_path(&self.palette.value(), &pr).cloned(), Source::File)
            }
            Store::PaletteProvider(id) => {
                let off = get_path(&self.palette.value(), &["providers", id, "enabled"])
                    == Some(&Value::Bool(false));
                (
                    Value::Bool(!off),
                    if off { Source::File } else { Source::Default },
                )
            }
            Store::PaletteProviderSettings(id) => {
                let mut v = get_path(&self.palette.value(), &["providers", id])
                    .cloned()
                    .unwrap_or(json!({}));
                if let Some(o) = v.as_object_mut() {
                    o.shift_remove("enabled");
                }
                (v, Source::File)
            }
            Store::None => (Value::Null, Source::Default),
        }
    }

    /// Effective rice.json with this machine's overrides merged in.
    #[cfg(test)]
    pub fn rice_effective(&self) -> Value {
        let top = &self.rice.value;
        let mine = get_path(top, &["machines", &self.host])
            .cloned()
            .unwrap_or(json!({}));
        deep_merge(top, &mine)
    }

    fn plugin_entry(&self, id: &str) -> Option<&Value> {
        self.shell
            .value
            .get("plugins")?
            .as_array()?
            .iter()
            .find(|e| e.get("id").and_then(Value::as_str) == Some(id))
    }

    fn widget_entry(&self, id: &str) -> Option<&Value> {
        for sec in ["left", "center", "right"] {
            if let Some(Value::Array(a)) = get_path(&self.shell.value, &["bar", "layout", sec])
                && let Some(e) = a.iter().find(|e| entry_id(e).as_deref() == Some(id))
            {
                return Some(e);
            }
        }
        None
    }

    /// The text of a file, for undo.
    pub fn snapshot(&self, f: FileId) -> String {
        match f {
            FileId::Rice => self.rice.text.clone(),
            FileId::Shell => self.shell.text.clone(),
            FileId::Palette => self.palette.text.clone(),
        }
    }

    pub fn restore(&mut self, f: FileId, text: &str) -> Result<()> {
        match f {
            FileId::Rice => self.rice.restore(text),
            FileId::Shell => {
                let was = bar_background(&self.shell.value);
                self.shell.restore(text)?;
                // The blur behind the bar follows the background; put it back too.
                let now = bar_background(&self.shell.value);
                if now != was && self.bar_cmd.is_some() {
                    self.set_background(&now)?;
                }
                Ok(())
            }
            FileId::Palette => self.palette.restore(text),
        }
    }

    /// Set the bar background: through omarchy-bar when it's there (it also
    /// syncs Hyprland's blur toggle and reloads Hyprland), else by writing
    /// .bar.background and dropping the older .bar.transparent.
    fn set_background(&mut self, want: &str) -> Result<bool> {
        if let Some(cmd) = self.bar_cmd.clone() {
            let before = self.shell.text.clone();
            let out = std::process::Command::new(&cmd)
                .args(["background", want])
                .output()
                .map_err(|e| anyhow!("{cmd}: {e}"))?;
            if !out.status.success() {
                bail!(
                    "omarchy-bar background {want}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            self.shell = JsonFile::load(self.paths.shell())?;
            return Ok(self.shell.text != before);
        }
        set_path(&mut self.shell.value, &["bar", "background"], json!(want));
        remove_path(&mut self.shell.value, &["bar", "transparent"]);
        self.shell.save()
    }

    pub fn file_of(st: &Setting) -> Option<FileId> {
        match st.store {
            Store::Rice(_) | Store::Shape(_) => Some(FileId::Rice),
            Store::ShellBar(_)
            | Store::ShellBarFused
            | Store::ShellBarBackground
            | Store::ShellPlugin { .. }
            | Store::ShellWidget { .. }
            | Store::RailShow { .. } => Some(FileId::Shell),
            Store::Palette(_) | Store::PaletteProvider(_) | Store::PaletteProviderSettings(_) => {
                Some(FileId::Palette)
            }
            Store::None => None,
        }
    }

    /// Change a setting (the value is validated and clamped first). Returns
    /// the file that changed, if any.
    pub fn set(&mut self, st: &Setting, v: Value) -> Result<Option<FileId>> {
        let v = normalize(st, v)?;
        let changed = match &st.store {
            Store::Rice(p) => {
                let full = self.rice_path(p, self.machine_scope);
                let fr: Vec<&str> = full.iter().map(|x| x.as_str()).collect();
                if self.rice.value.get("version").is_none() {
                    set_path(&mut self.rice.value, &["version"], json!(1));
                }
                set_path(&mut self.rice.value, &fr, v);
                self.rice.save()?
            }
            Store::Shape(k) => {
                if self.theme.is_empty() {
                    bail!("no current theme (is jaf-window-shape installed?)");
                }
                if self.rice.value.get("version").is_none() {
                    set_path(&mut self.rice.value, &["version"], json!(1));
                }
                let theme = self.theme.clone();
                set_path(&mut self.rice.value, &["windowShape", &theme, k], v);
                self.rice.save()?
            }
            Store::ShellBar(k) => {
                set_path(&mut self.shell.value, &["bar", k], v);
                self.shell.save()?
            }
            Store::ShellBarFused => {
                let stored = match v.as_str() {
                    Some("always") => json!(true),
                    Some("off") => json!(false),
                    _ => json!("rail"),
                };
                set_path(&mut self.shell.value, &["bar", "fused"], stored);
                self.shell.save()?
            }
            Store::ShellBarBackground => {
                let want = v.as_str().unwrap_or("opaque").to_string();
                self.set_background(&want)?
            }
            Store::ShellPlugin { id, path } => {
                let pr: Vec<&str> = path.iter().map(|x| x.as_str()).collect();
                let entry = self.plugin_entry_mut(id);
                if v.is_null() {
                    remove_path(entry, &pr);
                } else {
                    set_path(entry, &pr, v);
                }
                self.shell.save()?
            }
            Store::ShellWidget { id, key } => {
                let entry = self
                    .widget_entry_mut(id)
                    .ok_or_else(|| anyhow!("{id} isn't in the bar layout"))?;
                let o = entry.as_object_mut().unwrap();
                if o.contains_key(key.as_str()) {
                    o.insert(key.clone(), v);
                } else {
                    crate::files::insert_key(o, key, v);
                }
                self.shell.save()?
            }
            Store::RailShow { id } => {
                let entry = self
                    .widget_entry_mut(id)
                    .ok_or_else(|| anyhow!("{id} isn't in the bar layout"))?;
                let o = entry.as_object_mut().unwrap();
                if v == Value::Bool(false) {
                    if o.contains_key("rail") {
                        o.insert(s("rail"), Value::Bool(false));
                    } else {
                        crate::files::insert_key(o, "rail", Value::Bool(false));
                    }
                } else {
                    o.shift_remove("rail");
                }
                self.shell.save()?
            }
            Store::Palette(p) => {
                let pr: Vec<&str> = p.iter().map(|x| x.as_str()).collect();
                self.palette.set(&pr, &v)?
            }
            Store::PaletteProvider(id) => {
                if v == Value::Bool(false) {
                    self.palette
                        .set(&["providers", id, "enabled"], &Value::Bool(false))?
                } else {
                    let rest = get_path(&self.palette.value(), &["providers", id])
                        .and_then(Value::as_object)
                        .map(|o| o.keys().any(|k| k != "enabled"))
                        .unwrap_or(false);
                    if rest {
                        self.palette.remove(&["providers", id, "enabled"])?
                    } else {
                        self.palette.remove(&["providers", id])?
                    }
                }
            }
            Store::PaletteProviderSettings(id) => {
                let mut obj = v
                    .as_object()
                    .cloned()
                    .ok_or_else(|| anyhow!("settings must be a JSON object"))?;
                obj.shift_remove("enabled");
                if get_path(&self.palette.value(), &["providers", id, "enabled"])
                    == Some(&Value::Bool(false))
                {
                    obj.insert(s("enabled"), Value::Bool(false));
                }
                if obj.is_empty() {
                    self.palette.remove(&["providers", id])?
                } else {
                    self.palette.set(&["providers", id], &Value::Object(obj))?
                }
            }
            Store::None => bail!("{} is an action, not a setting", st.key),
        };
        Ok(if changed { Self::file_of(st) } else { None })
    }

    /// Back to the default. For rice settings in machine scope this drops the
    /// machine's override; in all-machines scope it drops the shared value.
    pub fn reset(&mut self, st: &Setting) -> Result<Option<FileId>> {
        match &st.store {
            Store::Rice(p) => {
                let full = self.rice_path(p, self.machine_scope);
                let fr: Vec<&str> = full.iter().map(|x| x.as_str()).collect();
                remove_path(&mut self.rice.value, &fr);
                // Drop objects the removal left empty (machines.<host>.windows,
                // then machines.<host>), but keep the top-level blocks.
                for depth in (2..fr.len()).rev() {
                    let parent = &fr[..depth];
                    if get_path(&self.rice.value, parent)
                        .and_then(Value::as_object)
                        .is_some_and(|o| o.is_empty())
                    {
                        remove_path(&mut self.rice.value, parent);
                    }
                }
                Ok(if self.rice.save()? {
                    Some(FileId::Rice)
                } else {
                    None
                })
            }
            Store::Shape(k) => {
                let theme = self.theme.clone();
                remove_path(&mut self.rice.value, &["windowShape", &theme, k]);
                for parent in [&["windowShape", theme.as_str()][..], &["windowShape"][..]] {
                    if get_path(&self.rice.value, parent)
                        .and_then(Value::as_object)
                        .is_some_and(|o| o.is_empty())
                    {
                        remove_path(&mut self.rice.value, parent);
                    }
                }
                Ok(if self.rice.save()? {
                    Some(FileId::Rice)
                } else {
                    None
                })
            }
            Store::None => Ok(None),
            _ => self.set(st, st.default.clone()),
        }
    }

    fn plugin_entry_mut(&mut self, id: &str) -> &mut Value {
        let root = self.shell.value.as_object_mut().unwrap();
        let list = root.entry("plugins").or_insert_with(|| json!([]));
        if !list.is_array() {
            *list = json!([]);
        }
        let arr = list.as_array_mut().unwrap();
        let idx = match arr
            .iter()
            .position(|e| e.get("id").and_then(Value::as_str) == Some(id))
        {
            Some(i) => i,
            None => {
                arr.push(json!({ "id": id }));
                arr.len() - 1
            }
        };
        &mut arr[idx]
    }

    fn widget_entry_mut(&mut self, id: &str) -> Option<&mut Value> {
        let mut at = None;
        for sec in ["left", "center", "right"] {
            if let Some(Value::Array(a)) = get_path(&self.shell.value, &["bar", "layout", sec])
                && let Some(i) = a.iter().position(|e| entry_id(e).as_deref() == Some(id))
            {
                at = Some((sec, i));
                break;
            }
        }
        let (sec, i) = at?;
        let e = self
            .shell
            .value
            .get_mut("bar")?
            .get_mut("layout")?
            .get_mut(sec)?
            .get_mut(i)?;
        // A bare string entry becomes { "id": ... } so it can carry a key.
        if e.is_string() {
            *e = json!({ "id": id });
        }
        Some(e)
    }
}

/// "omarchy.active-window" -> "Active window".
pub fn widget_name(id: &str) -> String {
    let base = id.rsplit('.').next().unwrap_or(id).replace(['-', '_'], " ");
    let mut c = base.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => id.to_string(),
    }
}

fn entry_id(e: &Value) -> Option<String> {
    match e {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => o.get("id").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

fn discover_providers(paths: &Paths) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for dir in [
        paths.palette_builtin_providers(),
        paths.palette_user_providers(),
    ] {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let Ok(text) = fs::read_to_string(e.path().join("provider.json")) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(id) = v.get("id").and_then(Value::as_str) else {
                continue;
            };
            let name = v
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string();
            // A user provider with a built-in's id replaces it.
            if let Some(slot) = out.iter_mut().find(|(i, _)| i == id) {
                slot.1 = name;
            } else {
                out.push((id.to_string(), name));
            }
        }
    }
    out
}

fn round_to(x: f64, step: f64) -> f64 {
    let r = (x / step).round() * step;
    (r * 10000.0).round() / 10000.0
}

/// Validate and clamp a value for a setting.
pub fn normalize(st: &Setting, v: Value) -> Result<Value> {
    if v.is_null() {
        return if st.auto.is_some() || st.default.is_null() {
            Ok(Value::Null)
        } else {
            bail!("{} needs a value", st.key)
        };
    }
    Ok(match &st.kind {
        Kind::Bool | Kind::Provider => {
            Value::Bool(v.as_bool().ok_or_else(|| anyhow!("{} is on/off", st.key))?)
        }
        Kind::Int { min, max, .. } => {
            let n = v
                .as_f64()
                .ok_or_else(|| anyhow!("{} takes a whole number", st.key))?;
            json!((n.round() as i64).clamp(*min, *max))
        }
        Kind::Float { min, max, step } => {
            let n = v
                .as_f64()
                .ok_or_else(|| anyhow!("{} takes a number", st.key))?;
            json!(round_to(n.clamp(*min, *max), *step))
        }
        Kind::Choice(opts) => {
            let x = v
                .as_str()
                .ok_or_else(|| anyhow!("{} is one of {}", st.key, opts.join(", ")))?;
            if !opts.iter().any(|o| o == x) {
                bail!("{} is one of {}", st.key, opts.join(", "));
            }
            json!(x)
        }
        Kind::Text => json!(v.as_str().ok_or_else(|| anyhow!("{} takes text", st.key))?),
        Kind::List => {
            let a = v
                .as_array()
                .ok_or_else(|| anyhow!("{} takes a list", st.key))?;
            let items: Vec<Value> = a
                .iter()
                .filter_map(|x| x.as_str())
                .filter(|x| !x.trim().is_empty())
                .map(|x| json!(x.trim()))
                .collect();
            Value::Array(items)
        }
        Kind::Map => {
            let o = v
                .as_object()
                .ok_or_else(|| anyhow!("{} takes key = value pairs", st.key))?;
            let mut m = Map::new();
            for (k, x) in o {
                let x = x
                    .as_str()
                    .ok_or_else(|| anyhow!("{}: \"{k}\" needs a text value", st.key))?;
                m.insert(k.clone(), json!(x));
            }
            Value::Object(m)
        }
        Kind::Multi(opts) => {
            let a = v
                .as_array()
                .ok_or_else(|| anyhow!("{} takes a list of {}", st.key, opts.join(", ")))?;
            let mut out = Vec::new();
            for x in a {
                let x = x.as_str().unwrap_or("");
                if !opts.iter().any(|o| o == x) {
                    bail!("{}: {x} isn't one of {}", st.key, opts.join(", "));
                }
                if !out.contains(&json!(x)) {
                    out.push(json!(x));
                }
            }
            // Keep the fixed order.
            let ordered: Vec<Value> = opts
                .iter()
                .filter(|o| out.contains(&json!(o)))
                .map(|o| json!(o))
                .collect();
            Value::Array(ordered)
        }
        Kind::Json => v,
        Kind::Commands => {
            let a = v.as_array().ok_or_else(|| anyhow!("commands is a list"))?;
            for (i, c) in a.iter().enumerate() {
                let ok = c
                    .get("label")
                    .and_then(Value::as_str)
                    .is_some_and(|x| !x.is_empty())
                    && c.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|x| !x.is_empty());
                if !ok {
                    bail!("command {} needs a label and a command", i + 1);
                }
            }
            v
        }
        Kind::Action(_) => bail!("{} is an action", st.key),
    })
}

/// Parse a CLI value for a setting.
pub fn parse_cli(st: &Setting, raw: &str) -> Result<Value> {
    let t = raw.trim();
    if st.auto.is_some() && t.eq_ignore_ascii_case(st.auto.unwrap()) {
        return Ok(Value::Null);
    }
    Ok(match &st.kind {
        Kind::Bool | Kind::Provider => match t.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" | "1" => json!(true),
            "false" | "off" | "no" | "0" => json!(false),
            _ => bail!("{} is on/off (true/false)", st.key),
        },
        Kind::Int { .. } | Kind::Float { .. } => {
            json!(
                t.parse::<f64>()
                    .map_err(|_| anyhow!("{} takes a number", st.key))?
            )
        }
        Kind::Choice(_) | Kind::Text => json!(raw.replace("\\n", "\n")),
        Kind::List | Kind::Multi(_) => {
            if t.starts_with('[') {
                serde_json::from_str(t)?
            } else {
                Value::Array(
                    t.split(',')
                        .map(|x| json!(x.trim()))
                        .filter(|x| x != &json!(""))
                        .collect(),
                )
            }
        }
        Kind::Map | Kind::Json | Kind::Commands => serde_json::from_str(t)?,
        Kind::Action(_) => bail!("{} is an action; run it from the TUI", st.key),
    })
}

/// A value as one line of text.
pub fn display(st: &Setting, v: &Value) -> String {
    if v.is_null() {
        return st.auto.unwrap_or("—").to_string();
    }
    match (&st.kind, v) {
        (Kind::Bool | Kind::Provider, Value::Bool(b)) => if *b { "on" } else { "off" }.into(),
        (Kind::Text, Value::String(x)) => x.replace('\n', "\\n"),
        (_, Value::String(x)) => x.clone(),
        (Kind::List | Kind::Multi(_), Value::Array(a)) => {
            if a.is_empty() {
                "(none)".into()
            } else {
                a.iter()
                    .map(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| x.to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        (Kind::Commands, Value::Array(a)) => {
            format!("{} command{}", a.len(), if a.len() == 1 { "" } else { "s" })
        }
        (Kind::Map, Value::Object(o)) => {
            if o.is_empty() {
                "(none)".into()
            } else {
                o.iter()
                    .map(|(k, x)| format!("{k}={}", x.as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("  ")
            }
        }
        (_, other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Step a numeric/choice/bool setting by `dir` steps (sign = direction).
#[cfg(test)]
pub fn nudge(st: &Setting, v: &Value, dir: i64) -> Option<Value> {
    match &st.kind {
        Kind::Bool | Kind::Provider => Some(json!(!v.as_bool().unwrap_or(false))),
        Kind::Int { min, max, step } => {
            let cur = if v.is_null() {
                // From "auto": start at the bottom going up, the top going down.
                if dir > 0 { *min - step } else { *max + step }
            } else {
                v.as_i64().unwrap_or(*min)
            };
            let next = cur + dir * step;
            if st.auto.is_some() && next < *min {
                return Some(Value::Null);
            }
            Some(json!(next.clamp(*min, *max)))
        }
        Kind::Float { min, max, step } => {
            let cur = v.as_f64().unwrap_or(*min);
            Some(json!(round_to(
                (cur + dir as f64 * step).clamp(*min, *max),
                *step
            )))
        }
        Kind::Choice(opts) => {
            let i = opts
                .iter()
                .position(|o| Some(o.as_str()) == v.as_str())
                .unwrap_or(0) as i64;
            let n = opts.len() as i64;
            Some(json!(opts[((i + dir).rem_euclid(n)) as usize]))
        }
        _ => None,
    }
}

/// A test fixture: a temporary config tree.
#[cfg(test)]
pub mod testing {
    use super::*;
    use std::path::PathBuf;

    pub fn tree(name: &str, shell: &str, rice: &str, palette: &str) -> (Ctx, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jaf-rice-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cfg = dir.join("config");
        fs::create_dir_all(cfg.join("omarchy/extensions")).unwrap();
        fs::write(cfg.join("omarchy/shell.json"), shell).unwrap();
        fs::write(cfg.join("omarchy/rice.json"), rice).unwrap();
        fs::write(cfg.join("omarchy/extensions/jaf-palette.json"), palette).unwrap();
        let p = cfg.join("omarchy/plugins/jaf.palette/providers/emoji");
        fs::create_dir_all(&p).unwrap();
        fs::write(
            p.join("provider.json"),
            r#"{ "id": "emoji", "name": "Emoji" }"#,
        )
        .unwrap();
        let paths = Paths { config: cfg };
        let mut ctx = Ctx::load(paths, "laptop".into()).unwrap();
        // Never run the real omarchy-bar against the live shell.json.
        ctx.bar_cmd = None;
        (ctx, dir)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::tree;
    use super::*;

    const SHELL: &str = "{\n  \"bar\": {\n    \"position\": \"left\",\n    \"layout\": {\n      \"left\": [\n        \"jaf.launcher\",\n        {\n          \"id\": \"jaf.workspaces\",\n          \"island\": \"workspaces\"\n        }\n      ],\n      \"center\": [],\n      \"right\": [\n        {\n          \"id\": \"jaf.sysmon\",\n          \"rail\": false\n        }\n      ]\n    }\n  },\n  \"plugins\": [\n    {\n      \"id\": \"jaf.frame\",\n      \"width\": 6\n    }\n  ],\n  \"version\": 1\n}\n";
    const RICE: &str = "{\n  \"version\": 1,\n  \"windows\": {\n    \"glow\": true,\n    \"dim\": 0.12\n  },\n  \"machines\": {\n    \"laptop\": {\n      \"windows\": {\n        \"dim\": 0.3\n      }\n    }\n  }\n}\n";
    const PAL: &str = "{\n  // Rows shown before the list scrolls.\n  \"maxVisibleRows\": 8,\n  // Providers.\n  \"providers\": {\n    // \"emoji\": { \"enabled\": false },\n  }\n}\n";

    #[test]
    fn untouched_shell_round_trips() {
        let (mut ctx, dir) = tree("rt", SHELL, RICE, PAL);
        assert!(
            !ctx.shell.save().unwrap(),
            "saving an untouched file rewrote it"
        );
        assert_eq!(fs::read_to_string(ctx.paths.shell()).unwrap(), SHELL);
        let st = ctx.find("frame.width").unwrap();
        ctx.set(&st, json!(8)).unwrap();
        let after = fs::read_to_string(ctx.paths.shell()).unwrap();
        let diff: Vec<_> = SHELL
            .lines()
            .zip(after.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(diff, vec![("      \"width\": 6", "      \"width\": 8")]);
        assert_eq!(SHELL.lines().count(), after.lines().count());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn window_shape_per_theme() {
        let (mut ctx, dir) = tree("shape", SHELL, RICE, PAL);
        ctx.theme = "nothing".into();
        ctx.shape_base = json!({ "corners": "cut2", "size": 36 });
        // The theme's own values are the defaults.
        let corners = ctx.find("shape.corners").unwrap();
        assert_eq!(ctx.get(&corners), (json!("cut2"), Source::Default));
        let border = ctx.find("shape.border").unwrap();
        assert_eq!(ctx.get(&border), (json!("solid"), Source::Default));
        assert!(ctx.set(&border, json!("sparkles")).is_err());
        ctx.set(&border, json!("dots")).unwrap();
        let size = ctx.find("shape.size").unwrap();
        ctx.set(&size, json!(500)).unwrap();
        assert_eq!(
            get_path(&ctx.rice.value, &["windowShape", "nothing"]),
            Some(&json!({ "border": "dots", "size": 80 }))
        );
        // Another theme doesn't see them.
        ctx.theme = "tron".into();
        assert_eq!(ctx.get(&border).1, Source::Default);
        ctx.theme = "nothing".into();
        ctx.reset(&border).unwrap();
        ctx.reset(&size).unwrap();
        assert_eq!(ctx.rice.value.get("windowShape"), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rice_scope() {
        let (mut ctx, dir) = tree("scope", SHELL, RICE, PAL);
        let dim = ctx.find("windows.dim").unwrap();
        assert_eq!(ctx.get(&dim), (json!(0.3), Source::ThisMachine));
        let glow = ctx.find("windows.glow").unwrap();
        assert_eq!(ctx.get(&glow), (json!(true), Source::AllMachines));
        let range = ctx.find("windows.glowRange").unwrap();
        assert_eq!(ctx.get(&range), (json!(18), Source::Default));
        ctx.machine_scope = true;
        ctx.set(&range, json!(30)).unwrap();
        assert_eq!(
            get_path(
                &ctx.rice.value,
                &["machines", "laptop", "windows", "glowRange"]
            ),
            Some(&json!(30))
        );
        assert_eq!(get_path(&ctx.rice.value, &["windows", "glowRange"]), None);
        assert_eq!(ctx.rice_effective()["windows"]["glowRange"], json!(30));
        ctx.reset(&dim).unwrap();
        assert_eq!(ctx.get(&dim), (json!(0.12), Source::AllMachines));
        ctx.reset(&range).unwrap();
        // Nothing left for laptop: the empty objects go too.
        assert_eq!(ctx.rice.value["machines"], json!({}));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fused_and_background() {
        let (mut ctx, dir) = tree("bar", SHELL, RICE, PAL);
        ctx.bar_cmd = None;
        let fused = ctx.find("bar.fused").unwrap();
        // Absent: the default, rail.
        assert_eq!(ctx.get(&fused).0, json!("rail"));
        for (old, read) in [
            (json!(true), "always"),
            (json!(false), "off"),
            (json!("rail"), "rail"),
        ] {
            set_path(&mut ctx.shell.value, &["bar", "fused"], old);
            assert_eq!(ctx.get(&fused).0, json!(read));
        }
        for (choice, stored) in [
            ("always", json!(true)),
            ("off", json!(false)),
            ("rail", json!("rail")),
        ] {
            ctx.set(&fused, json!(choice)).unwrap();
            assert_eq!(get_path(&ctx.shell.value, &["bar", "fused"]), Some(&stored));
            let on_disk: Value =
                serde_json::from_str(&fs::read_to_string(ctx.paths.shell()).unwrap()).unwrap();
            assert_eq!(on_disk["bar"]["fused"], stored);
        }
        assert!(normalize(&fused, json!("sometimes")).is_err());

        let bg = ctx.find("bar.background").unwrap();
        assert_eq!(ctx.get(&bg), (json!("opaque"), Source::Default));
        set_path(&mut ctx.shell.value, &["bar", "transparent"], json!(true));
        assert_eq!(ctx.get(&bg).0, json!("none"));
        ctx.set(&bg, json!("glassy")).unwrap();
        assert_eq!(ctx.get(&bg).0, json!("glassy"));
        assert!(get_path(&ctx.shell.value, &["bar", "transparent"]).is_none());
        let glass = ctx.find("bar.glassOpacity").unwrap();
        assert_eq!(ctx.get(&glass).0, json!(0.35));
        ctx.set(&glass, json!(0.99)).unwrap();
        assert_eq!(ctx.get(&glass).0, json!(0.95));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rail_flags() {
        let (mut ctx, dir) = tree("rail", SHELL, RICE, PAL);
        let sys = ctx.find("rail.show.jaf.sysmon").unwrap();
        assert_eq!(ctx.get(&sys).0, json!(false));
        ctx.set(&sys, json!(true)).unwrap();
        assert!(
            ctx.widget_entry("jaf.sysmon")
                .unwrap()
                .get("rail")
                .is_none()
        );
        let launcher = ctx.find("rail.show.jaf.launcher").unwrap();
        ctx.set(&launcher, json!(false)).unwrap();
        assert_eq!(
            ctx.widget_entry("jaf.launcher").unwrap(),
            &json!({"id": "jaf.launcher", "rail": false})
        );
        // The other entries are untouched.
        assert_eq!(
            ctx.widget_entry("jaf.workspaces").unwrap(),
            &json!({"id": "jaf.workspaces", "island": "workspaces"})
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clamping_and_parsing() {
        let (ctx, dir) = tree("clamp", SHELL, RICE, PAL);
        let w = ctx.find("frame.width").unwrap();
        assert_eq!(normalize(&w, json!(99)).unwrap(), json!(40));
        assert_eq!(normalize(&w, json!(0.4)).unwrap(), json!(1));
        let g = ctx.find("windows.glowStrength").unwrap();
        assert_eq!(nudge(&g, &json!(0.55), 1), Some(json!(0.6)));
        assert_eq!(normalize(&g, json!(2)).unwrap(), json!(1.0));
        let r = ctx.find("frame.radius").unwrap();
        assert_eq!(parse_cli(&r, "auto").unwrap(), Value::Null);
        assert_eq!(nudge(&r, &json!(0), -1), Some(Value::Null));
        assert_eq!(nudge(&r, &Value::Null, 1), Some(json!(0)));
        let m = ctx.find("rail.metrics").unwrap();
        assert_eq!(
            normalize(&m, json!(["RAM", "CPU", "RAM"])).unwrap(),
            json!(["CPU", "RAM"])
        );
        assert!(normalize(&m, json!(["NOPE"])).is_err());
        let pos = ctx.find("bar.position").unwrap();
        assert!(normalize(&pos, json!("middle")).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn palette_providers_keep_comments() {
        let (mut ctx, dir) = tree("pal", SHELL, RICE, PAL);
        let e = ctx.find("palette.provider.emoji.enabled").unwrap();
        assert_eq!(ctx.get(&e).0, json!(true));
        ctx.set(&e, json!(false)).unwrap();
        assert_eq!(ctx.get(&e).0, json!(false));
        let rows = ctx.find("palette.maxVisibleRows").unwrap();
        ctx.set(&rows, json!(12)).unwrap();
        ctx.set(&e, json!(true)).unwrap();
        let text = fs::read_to_string(ctx.paths.palette()).unwrap();
        for c in [
            "// Rows shown before the list scrolls.",
            "// Providers.",
            "// \"emoji\": { \"enabled\": false },",
        ] {
            assert!(text.contains(c), "lost {c}:\n{text}");
        }
        assert_eq!(ctx.palette.value()["maxVisibleRows"], json!(12));
        assert!(ctx.palette.value()["providers"].get("emoji").is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
