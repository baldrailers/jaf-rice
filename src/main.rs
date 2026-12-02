//! Rice (jaf-rice): fine-tune the look of this Omarchy setup and the
//! command palette, live.
//!
//!   jaf-rice [--section NAME]    open the settings window (on a section)
//!   jaf-rice list [--json]       every setting, its value and where it's from
//!   jaf-rice get KEY
//!   jaf-rice set KEY VALUE [--machine]
//!   jaf-rice reset KEY [--machine]
//!
//! It edits three files, all under ~/.config/omarchy (see files.rs):
//!   rice.json         the window look (Hyprland), per machine if you like;
//!                     applied with `hyprctl eval 'jaf_rice_apply()'`
//!   shell.json        bar, frame, drawers and rail; the shell reloads it
//!   extensions/jaf-palette.json   the command palette (comments kept)

mod files;
mod gui;
mod settings;

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use files::Paths;
use serde_json::{Value, json};
use settings::{Ctx, FileId, Kind};

#[derive(Parser)]
#[command(
    name = "jaf-rice",
    version,
    about = "Fine-tune the rice and the command palette, live"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Open the window on this section: windows, shape, bar, edges (or drawers), rail, palette.
    #[arg(long)]
    section: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// List every setting with its value.
    List {
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print a setting's value.
    Get { key: String },
    /// Change a setting (lists: comma-separated or JSON; maps and commands: JSON).
    Set {
        key: String,
        value: String,
        /// Window-look settings: change this machine's override, not the shared value.
        #[arg(long)]
        machine: bool,
    },
    /// Put a setting back to its default.
    Reset {
        key: String,
        #[arg(long)]
        machine: bool,
    },
}

/// After a write: Hyprland re-reads rice.json; the shell and the palette
/// watch their files themselves.
pub fn apply_now(f: FileId) {
    if f == FileId::Rice {
        let _ = std::process::Command::new("hyprctl")
            .args(["eval", "jaf_rice_apply()"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn main() {
    let cli = Cli::parse();
    let Some(cmd) = cli.cmd else {
        std::process::exit(gui::run(cli.section.as_deref()));
    };
    if let Err(e) = run(cmd) {
        eprintln!("jaf-rice: {e:#}");
        std::process::exit(1);
    }
}

fn run(cmd: Cmd) -> Result<()> {
    let mut ctx = Ctx::load(Paths::from_env(), files::hostname())?;
    match cmd {
        Cmd::List { json } => {
            use std::fmt::Write as _;
            let reg = ctx.registry();
            let mut out = String::new();
            if json {
                let rows: Vec<Value> = reg
                    .iter()
                    .filter(|s| !matches!(s.kind, Kind::Action(_)))
                    .map(|s| {
                        let (v, src) = ctx.get(s);
                        json!({ "key": s.key, "section": s.section.title(), "label": s.label,
                                "value": v, "default": s.default, "source": src.tag(), "help": s.help })
                    })
                    .collect();
                out = serde_json::to_string_pretty(&rows)? + "\n";
            } else {
                let w = reg.iter().map(|s| s.key.len()).max().unwrap_or(10);
                let mut last = None;
                for s in reg.iter().filter(|s| !matches!(s.kind, Kind::Action(_))) {
                    if last != Some(s.section) {
                        let _ = writeln!(out, "# {} ({})", s.section.title(), s.section.file());
                        last = Some(s.section);
                    }
                    let (v, src) = ctx.get(s);
                    // Where a window-look value comes from: all machines, this one, or the default.
                    let tag = if matches!(s.store, settings::Store::Rice(_)) {
                        format!("  [{}]", src.tag())
                    } else {
                        String::new()
                    };
                    let _ = writeln!(out, "{:w$}  {}{}", s.key, settings::display(s, &v), tag);
                }
            }
            // A closed pipe (| head) isn't an error worth a panic.
            let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
        }
        Cmd::Get { key } => {
            let st = ctx
                .find(&key)
                .ok_or_else(|| anyhow!("no setting {key} (see `jaf-rice list`)"))?;
            let (v, _) = ctx.get(&st);
            match &v {
                Value::String(s) => println!("{s}"),
                Value::Null => println!("{}", st.auto.unwrap_or("null")),
                other => println!("{}", serde_json::to_string(other)?),
            }
        }
        Cmd::Set {
            key,
            value,
            machine,
        } => {
            ctx.machine_scope = machine;
            let st = ctx
                .find(&key)
                .ok_or_else(|| anyhow!("no setting {key} (see `jaf-rice list`)"))?;
            let v = settings::parse_cli(&st, &value)?;
            if let Some(f) = ctx.set(&st, v)? {
                apply_now(f);
            }
            let (v, _) = ctx.get(&st);
            println!("{} = {}", st.key, settings::display(&st, &v));
        }
        Cmd::Reset { key, machine } => {
            ctx.machine_scope = machine;
            let st = ctx
                .find(&key)
                .ok_or_else(|| anyhow!("no setting {key} (see `jaf-rice list`)"))?;
            if let Some(f) = ctx.reset(&st)? {
                apply_now(f);
            }
            let (v, _) = ctx.get(&st);
            println!("{} = {}", st.key, settings::display(&st, &v));
        }
    }
    Ok(())
}
