//! The settings window: a sidebar of sections and a preferences page each,
//! built from the registry. Every change is written as it's made (number
//! fields after a short pause) and applied live; Ctrl+Z steps back.

use crate::files::{self, Paths};
use crate::settings::{self, Ctx, FileId, Kind, Section, Setting, Source, Store};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

const APP_ID: &str = "dev.jaf.Rice";
const DEBOUNCE: Duration = Duration::from_millis(150);

thread_local! {
    static THEME_WATCH: RefCell<Option<gio::FileMonitor>> = const { RefCell::new(None) };
}

thread_local! {
    static START: RefCell<Option<Section>> = const { RefCell::new(None) };
}

/// Open the window, on `section` if given ("windows", "shape", "bar",
/// "drawers", "rail", "palette").
pub fn run(section: Option<&str>) -> i32 {
    let start = section.and_then(|s| {
        let s = s.to_ascii_lowercase();
        Section::ALL.into_iter().find(|x| {
            x.title().to_ascii_lowercase().starts_with(&s)
                || (*x == Section::Drawers && (s == "drawers" || s == "zones"))
                || (*x == Section::Shape && s == "shape")
        })
    });
    START.with(|t| *t.borrow_mut() = start);
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build);
    app.set_accels_for_action("win.undo", &["<Control>z"]);
    // clap has already read the command line.
    let code = app.run_with_args(&["jaf-rice"]);
    i32::from(code.get())
}

struct App {
    ctx: RefCell<Ctx>,
    undo: RefCell<Vec<(FileId, String)>>,
    toasts: adw::ToastOverlay,
    content: adw::Bin,
    section: Cell<Section>,
    apply_src: RefCell<Option<glib::SourceId>>,
    expanded: RefCell<HashSet<String>>,
    sidebar: gtk::ListBox,
}

impl App {
    fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).timeout(3).build());
    }

    /// Write a change; returns whether a file changed.
    fn change(self: &Rc<Self>, st: &Setting, v: Value) -> bool {
        let Some(file) = Ctx::file_of(st) else {
            return false;
        };
        let before = self.ctx.borrow().snapshot(file);
        let res = self.ctx.borrow_mut().set(st, v);
        match res {
            Ok(Some(f)) => {
                self.undo.borrow_mut().push((f, before));
                self.after_write(f);
                // Glass opacity only matters on a glassy bar: redraw so its row
                // turns sensitive or not.
                if st.key == "bar.background" {
                    self.rebuild_later();
                }
                true
            }
            Ok(None) => false,
            Err(e) => {
                self.toast(&format!("{e:#}"));
                false
            }
        }
    }

    fn reset(self: &Rc<Self>, st: &Setting) {
        let Some(file) = Ctx::file_of(st) else { return };
        let before = self.ctx.borrow().snapshot(file);
        let res = self.ctx.borrow_mut().reset(st);
        match res {
            Ok(Some(f)) => {
                self.undo.borrow_mut().push((f, before));
                self.after_write(f);
            }
            Ok(None) => {}
            Err(e) => self.toast(&format!("{e:#}")),
        }
        self.rebuild_later();
    }

    fn undo(self: &Rc<Self>) {
        let Some((f, text)) = self.undo.borrow_mut().pop() else {
            self.toast("Nothing to undo");
            return;
        };
        let res = self.ctx.borrow_mut().restore(f, &text);
        match res {
            Ok(()) => {
                self.after_write(f);
                self.toast(&format!("Undid the last change to {}", file_name(f)));
            }
            Err(e) => self.toast(&format!("{e:#}")),
        }
        self.rebuild_later();
    }

    /// rice.json changes reach Hyprland through `hyprctl eval`, a moment
    /// after the last one (so dragging a value doesn't fire it every step).
    fn after_write(self: &Rc<Self>, f: FileId) {
        if f != FileId::Rice {
            return;
        }
        if let Some(id) = self.apply_src.borrow_mut().take() {
            id.remove();
        }
        let me = self.clone();
        let id = glib::timeout_add_local_once(DEBOUNCE, move || {
            me.apply_src.borrow_mut().take();
            spawn(&["hyprctl", "eval", "jaf_rice_apply()"]);
        });
        *self.apply_src.borrow_mut() = Some(id);
    }

    fn rebuild_later(self: &Rc<Self>) {
        let me = self.clone();
        glib::idle_add_local_once(move || me.show(me.section.get(), true));
    }

    /// Show a section's page (rebuilt from the files).
    fn show(self: &Rc<Self>, section: Section, keep_scroll: bool) {
        let old_scroll = if keep_scroll {
            scroll_of(&self.content).map(|a| a.value())
        } else {
            None
        };
        self.section.set(section);
        // The theme may have changed since: the shape page is per theme.
        if section == Section::Shape {
            let (theme, base) = crate::settings::shape_info();
            let mut ctx = self.ctx.borrow_mut();
            (ctx.theme, ctx.shape_base) = (theme, base);
        }
        let page = self.page(section);
        self.content.set_child(Some(&page));
        if let Some(v) = old_scroll {
            let page = page.clone();
            glib::idle_add_local_once(move || {
                if let Some(a) = page
                    .first_child()
                    .and_downcast::<gtk::ScrolledWindow>()
                    .map(|s| s.vadjustment())
                {
                    a.set_value(v);
                }
            });
        }
    }

    fn page(self: &Rc<Self>, section: Section) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        let reg: Vec<Setting> = self
            .ctx
            .borrow()
            .registry()
            .into_iter()
            .filter(|s| s.section == section)
            .collect();
        let mut groups: Vec<(&'static str, adw::PreferencesGroup)> = Vec::new();
        for st in &reg {
            let (title, desc) = group_of(st);
            let group = match groups.iter().find(|(t, _)| *t == title) {
                Some((_, g)) => g.clone(),
                None => {
                    let g = adw::PreferencesGroup::builder().title(title).build();
                    if let Some(d) = desc {
                        g.set_description(Some(d));
                    }
                    page.add(&g);
                    groups.push((title, g.clone()));
                    g
                }
            };
            group.add(&self.row(st));
        }
        if (section == Section::Windows || section == Section::BarFrame)
            && let Some((_, g)) = groups.first()
        {
            let host = self.ctx.borrow().host.clone();
            let note = if self.ctx.borrow().machine_scope {
                format!("Window-look changes go to this machine ({host}) only.")
            } else {
                "Window-look changes apply to every machine; switch to \"This machine\" in the header for one.".to_string()
            };
            if section == Section::Windows {
                g.set_description(Some(&note));
            }
        }
        if section == Section::Shape
            && let Some((_, g)) = groups.first()
        {
            let theme = self.ctx.borrow().theme.clone();
            let note = if theme.is_empty() {
                "jaf-window-shape isn't installed, so there is nothing to change here.".to_string()
            } else {
                format!(
                    "For the {theme} theme: each theme starts from its own shape, and a reset puts that back. Applies at once to every window."
                )
            };
            g.set_description(Some(&note));
        }
        page
    }

    // ------------------------------------------------------------- rows

    fn row(self: &Rc<Self>, st: &Setting) -> gtk::Widget {
        let (v, src) = self.ctx.borrow().get(st);
        match &st.kind {
            Kind::Bool => {
                let row = adw::SwitchRow::builder()
                    .title(&st.label)
                    .subtitle(&st.help)
                    .active(v.as_bool().unwrap_or(false))
                    .build();
                let meta = self.meta(st, src, |w| row.add_suffix(w));
                let (me, st2) = (self.clone(), st.clone());
                row.connect_active_notify(move |r| {
                    me.change(&st2, json!(r.is_active()));
                    meta();
                });
                row.upcast()
            }
            Kind::Provider => {
                let id = match &st.store {
                    Store::PaletteProvider(id) => id.clone(),
                    _ => String::new(),
                };
                let row = adw::SwitchRow::builder()
                    .title(st.label.trim_start_matches("Source: "))
                    .subtitle(&id)
                    .active(v.as_bool().unwrap_or(true))
                    .build();
                let edit = gtk::Button::builder()
                    .icon_name("document-edit-symbolic")
                    .tooltip_text("Edit its settings (JSON)")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                row.add_suffix(&edit);
                let (me, st2) = (self.clone(), st.clone());
                row.connect_active_notify(move |r| {
                    me.change(&st2, json!(r.is_active()));
                });
                let me = self.clone();
                edit.connect_clicked(move |b| me.provider_dialog(b, &id));
                row.upcast()
            }
            Kind::Int { .. } | Kind::Float { .. } => {
                let (lo, hi, stp, digits) = match &st.kind {
                    Kind::Int { min, max, step } => (*min as f64, *max as f64, *step as f64, 0),
                    Kind::Float { min, max, step } => (*min, *max, *step, decimals(*step)),
                    _ => unreachable!(),
                };
                let cur = v
                    .as_f64()
                    .unwrap_or_else(|| st.default.as_f64().unwrap_or(lo));
                let adj = gtk::Adjustment::new(cur, lo, hi, stp, stp * 10.0, 0.0);
                let row = adw::SpinRow::builder()
                    .title(&st.label)
                    .subtitle(&st.help)
                    .adjustment(&adj)
                    .digits(digits)
                    .build();
                if st.key == "bar.glassOpacity" {
                    let bg = crate::settings::bar_background(&self.ctx.borrow().shell.value);
                    row.set_sensitive(bg == "glassy");
                    if bg != "glassy" {
                        row.set_subtitle(&format!("{} Only for a glassy bar.", st.help));
                    }
                }
                let meta = self.meta(st, src, |w| row.add_suffix(w));
                // "auto" (null) for settings that have it: a toggle beside the number.
                let auto = st.auto.map(|label| {
                    let t = gtk::ToggleButton::builder()
                        .label(label)
                        .valign(gtk::Align::Center)
                        .active(v.is_null())
                        .tooltip_text("Follow the theme")
                        .build();
                    row.add_suffix(&t);
                    row.set_sensitive(true);
                    t
                });
                if let Some(t) = &auto {
                    row.set_editable(!t.is_active());
                    let (me, st2, row2, meta2) =
                        (self.clone(), st.clone(), row.clone(), meta.clone());
                    t.connect_toggled(move |t| {
                        row2.set_editable(!t.is_active());
                        let v = if t.is_active() {
                            Value::Null
                        } else {
                            num(&st2, row2.value())
                        };
                        me.change(&st2, v);
                        meta2();
                    });
                }
                let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
                let (me, st2) = (self.clone(), st.clone());
                row.connect_value_notify(move |r| {
                    if let Some(id) = pending.borrow_mut().take() {
                        id.remove();
                    }
                    let (me, st2, meta, value, pending2) = (
                        me.clone(),
                        st2.clone(),
                        meta.clone(),
                        r.value(),
                        pending.clone(),
                    );
                    let id = glib::timeout_add_local_once(DEBOUNCE, move || {
                        pending2.borrow_mut().take();
                        me.change(&st2, num(&st2, value));
                        meta();
                    });
                    *pending.borrow_mut() = Some(id);
                });
                row.upcast()
            }
            Kind::Choice(opts) => {
                let list =
                    gtk::StringList::new(&opts.iter().map(String::as_str).collect::<Vec<_>>());
                let sel = opts
                    .iter()
                    .position(|o| Some(o.as_str()) == v.as_str())
                    .unwrap_or(0) as u32;
                let row = adw::ComboRow::builder()
                    .title(&st.label)
                    .subtitle(&st.help)
                    .model(&list)
                    .selected(sel)
                    .build();
                let meta = self.meta(st, src, |w| row.add_suffix(w));
                let (me, st2, opts) = (self.clone(), st.clone(), opts.clone());
                row.connect_selected_notify(move |r| {
                    if let Some(o) = opts.get(r.selected() as usize) {
                        me.change(&st2, json!(o));
                        meta();
                    }
                });
                row.upcast()
            }
            Kind::Text => {
                let row = adw::EntryRow::builder()
                    .title(&st.label)
                    .text(settings::display(st, &v))
                    .show_apply_button(true)
                    .tooltip_text(&st.help)
                    .build();
                let meta = self.meta(st, src, |w| row.add_suffix(w));
                let (me, st2) = (self.clone(), st.clone());
                row.connect_apply(move |r| {
                    me.change(&st2, json!(r.text().replace("\\n", "\n")));
                    meta();
                });
                row.upcast()
            }
            Kind::Multi(opts) => {
                let row = adw::ActionRow::builder()
                    .title(&st.label)
                    .subtitle(&st.help)
                    .build();
                let boxed = gtk::Box::builder()
                    .css_classes(["linked"])
                    .valign(gtk::Align::Center)
                    .build();
                let chosen: Vec<String> = v
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let buttons: Vec<gtk::ToggleButton> = opts
                    .iter()
                    .map(|o| {
                        let b = gtk::ToggleButton::builder()
                            .label(o.as_str())
                            .active(chosen.contains(o))
                            .build();
                        boxed.append(&b);
                        b
                    })
                    .collect();
                row.add_suffix(&boxed);
                let meta = self.meta(st, src, |w| row.add_suffix(w));
                let buttons = Rc::new(buttons);
                for b in buttons.iter() {
                    let (me, st2, all, opts, meta) = (
                        self.clone(),
                        st.clone(),
                        buttons.clone(),
                        opts.clone(),
                        meta.clone(),
                    );
                    b.connect_toggled(move |_| {
                        let v: Vec<Value> = all
                            .iter()
                            .zip(opts.iter())
                            .filter(|(b, _)| b.is_active())
                            .map(|(_, o)| json!(o))
                            .collect();
                        me.change(&st2, Value::Array(v));
                        meta();
                    });
                }
                row.upcast()
            }
            Kind::List => self.list_row(st, &v, src),
            Kind::Map => self.map_row(st, &v, src),
            Kind::Json => self.json_row(st, &v, src),
            Kind::Commands => self.commands_row(st, &v),
            Kind::Action(argv) => {
                let row = adw::ActionRow::builder()
                    .title(&st.label)
                    .subtitle(&st.help)
                    .activatable(true)
                    .build();
                let b = gtk::Button::builder()
                    .label("Run")
                    .valign(gtk::Align::Center)
                    .build();
                row.add_suffix(&b);
                row.set_activatable_widget(Some(&b));
                let argv = argv.clone();
                b.connect_clicked(move |_| {
                    spawn(&argv.iter().map(String::as_str).collect::<Vec<_>>())
                });
                row.upcast()
            }
        }
    }

    /// The reset button (shown when the value isn't the default) and, for
    /// window-look settings, where the value comes from. Returns a refresher.
    fn meta(
        self: &Rc<Self>,
        st: &Setting,
        src: Source,
        add: impl Fn(&gtk::Widget),
    ) -> Rc<dyn Fn()> {
        let label = gtk::Label::builder()
            .css_classes(["dim-label", "caption"])
            .valign(gtk::Align::Center)
            .build();
        let reset = gtk::Button::builder()
            .icon_name("edit-undo-symbolic")
            .tooltip_text("Back to the default")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        add(label.upcast_ref());
        add(reset.upcast_ref());
        let is_rice = matches!(st.store, Store::Rice(_));
        // Lists, maps and commands hold your own entries; "back to the
        // default" would wipe them, so they get no reset button.
        let resettable = !matches!(
            st.kind,
            Kind::List | Kind::Map | Kind::Json | Kind::Commands
        );
        let (me, st2) = (self.clone(), st.clone());
        let refresh: Rc<dyn Fn()> = Rc::new({
            let (label, reset, me, st2) = (label.clone(), reset.clone(), me.clone(), st2.clone());
            move || {
                let (v, src) = me.ctx.borrow().get(&st2);
                // A machine override is worth resetting even at the default value.
                let overridden = is_rice && src == Source::ThisMachine;
                reset.set_visible(resettable && (v != st2.default || overridden));
                label.set_visible(overridden);
                label.set_label("this machine");
            }
        });
        let _ = src;
        refresh();
        reset.connect_clicked(move |_| me.reset(&st2));
        refresh
    }

    fn expander(self: &Rc<Self>, st: &Setting, subtitle: &str) -> adw::ExpanderRow {
        let row = adw::ExpanderRow::builder()
            .title(&st.label)
            .subtitle(subtitle)
            .build();
        row.set_tooltip_text(Some(&st.help));
        row.set_expanded(self.expanded.borrow().contains(&st.key));
        let (me, key) = (self.clone(), st.key.clone());
        row.connect_expanded_notify(move |r| {
            if r.is_expanded() {
                me.expanded.borrow_mut().insert(key.clone());
            } else {
                me.expanded.borrow_mut().remove(&key);
            }
        });
        row
    }

    fn list_row(self: &Rc<Self>, st: &Setting, v: &Value, src: Source) -> gtk::Widget {
        let items: Vec<String> = v
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let row = self.expander(st, &st.help);
        self.meta(st, src, |w| row.add_suffix(w));
        let items = Rc::new(items);
        for (i, item) in items.iter().enumerate() {
            let e = adw::EntryRow::builder()
                .title(format!("{}", i + 1))
                .text(item)
                .show_apply_button(true)
                .build();
            let del = remove_button();
            e.add_suffix(&del);
            let (me, st2, all) = (self.clone(), st.clone(), items.clone());
            e.connect_apply(move |e| {
                let mut v = (*all).clone();
                v[i] = e.text().to_string();
                me.change(&st2, json!(v));
                me.rebuild_later();
            });
            let (me, st2, all) = (self.clone(), st.clone(), items.clone());
            del.connect_clicked(move |_| {
                let mut v = (*all).clone();
                v.remove(i);
                me.change(&st2, json!(v));
                me.rebuild_later();
            });
            row.add_row(&e);
        }
        let add = adw::EntryRow::builder()
            .title("Add")
            .show_apply_button(true)
            .build();
        let (me, st2, all) = (self.clone(), st.clone(), items.clone());
        add.connect_apply(move |e| {
            let t = e.text().trim().to_string();
            if t.is_empty() {
                return;
            }
            let mut v = (*all).clone();
            v.push(t);
            me.change(&st2, json!(v));
            me.rebuild_later();
        });
        row.add_row(&add);
        row.upcast()
    }

    fn map_row(self: &Rc<Self>, st: &Setting, v: &Value, src: Source) -> gtk::Widget {
        let map: Map<String, Value> = v.as_object().cloned().unwrap_or_default();
        let row = self.expander(st, &st.help);
        self.meta(st, src, |w| row.add_suffix(w));
        let map = Rc::new(map);
        for (k, val) in map.iter() {
            let e = adw::EntryRow::builder()
                .title(k.as_str())
                .text(val.as_str().unwrap_or(""))
                .show_apply_button(true)
                .build();
            let del = remove_button();
            e.add_suffix(&del);
            let (me, st2, all, k2) = (self.clone(), st.clone(), map.clone(), k.clone());
            e.connect_apply(move |e| {
                let mut m = (*all).clone();
                m.insert(k2.clone(), json!(e.text().to_string()));
                me.change(&st2, Value::Object(m));
                me.rebuild_later();
            });
            let (me, st2, all, k2) = (self.clone(), st.clone(), map.clone(), k.clone());
            del.connect_clicked(move |_| {
                let mut m = (*all).clone();
                m.shift_remove(&k2);
                me.change(&st2, Value::Object(m));
                me.rebuild_later();
            });
            row.add_row(&e);
        }
        let (hint, how) = if st.key == "zones.commands" {
            ("Add: zone = command", "Write it as zone = command")
        } else {
            ("Add: word = expansion", "Write it as word = expansion")
        };
        let add = adw::EntryRow::builder()
            .title(hint)
            .show_apply_button(true)
            .build();
        let (me, st2, all) = (self.clone(), st.clone(), map.clone());
        add.connect_apply(move |e| {
            let t = e.text().to_string();
            let Some((k, x)) = t.split_once('=') else {
                me.toast(how);
                return;
            };
            let (k, x) = (k.trim(), x.trim());
            if k.is_empty() {
                return;
            }
            let mut m = (*all).clone();
            m.insert(k.to_string(), json!(x));
            me.change(&st2, Value::Object(m));
            me.rebuild_later();
        });
        row.add_row(&add);
        row.upcast()
    }

    fn json_row(self: &Rc<Self>, st: &Setting, v: &Value, src: Source) -> gtk::Widget {
        let row = self.expander(st, &st.help);
        self.meta(st, src, |w| row.add_suffix(w));
        let (editor, buffer) = json_editor(v);
        let apply = gtk::Button::builder()
            .label("Apply")
            .halign(gtk::Align::End)
            .css_classes(["suggested-action"])
            .build();
        let col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .build();
        col.append(&editor);
        col.append(&apply);
        row.add_row(&col);
        let (me, st2) = (self.clone(), st.clone());
        apply.connect_clicked(move |_| {
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            match serde_json::from_str::<Value>(&text) {
                Ok(v) => {
                    if me.change(&st2, v) {
                        me.toast("Saved");
                    }
                    me.rebuild_later();
                }
                Err(e) => me.toast(&format!("Not valid JSON: {e}")),
            }
        });
        row.upcast()
    }

    fn commands_row(self: &Rc<Self>, st: &Setting, v: &Value) -> gtk::Widget {
        let cmds: Vec<Value> = v.as_array().cloned().unwrap_or_default();
        let row = self.expander(st, &settings::display(st, v));
        let cmds = Rc::new(cmds);
        const FIELDS: [(&str, &str); 5] = [
            ("label", "Label"),
            ("command", "Command"),
            ("keywords", "Keywords"),
            ("description", "Description"),
            ("icon", "Icon (a Nerd Font glyph)"),
        ];
        for (i, c) in cmds.iter().enumerate() {
            let sub = adw::ExpanderRow::builder()
                .title(
                    c.get("label")
                        .and_then(Value::as_str)
                        .unwrap_or("(no label)"),
                )
                .subtitle(c.get("command").and_then(Value::as_str).unwrap_or(""))
                .build();
            let key = format!("{}#{i}", st.key);
            sub.set_expanded(self.expanded.borrow().contains(&key));
            let me = self.clone();
            sub.connect_expanded_notify(move |r| {
                if r.is_expanded() {
                    me.expanded.borrow_mut().insert(key.clone());
                } else {
                    me.expanded.borrow_mut().remove(&key);
                }
            });
            for (field, title) in FIELDS {
                let e = adw::EntryRow::builder()
                    .title(title)
                    .text(c.get(field).and_then(Value::as_str).unwrap_or(""))
                    .show_apply_button(true)
                    .build();
                let (me, st2, all) = (self.clone(), st.clone(), cmds.clone());
                e.connect_apply(move |e| {
                    let mut v = (*all).clone();
                    let t = e.text().to_string();
                    if let Some(o) = v[i].as_object_mut() {
                        if t.trim().is_empty() && field != "label" && field != "command" {
                            o.shift_remove(field);
                        } else {
                            o.insert(field.to_string(), json!(t));
                        }
                    }
                    me.change(&st2, json!(v));
                    me.rebuild_later();
                });
                sub.add_row(&e);
            }
            let term = adw::SwitchRow::builder()
                .title("Run in a terminal")
                .active(c.get("terminal").and_then(Value::as_bool).unwrap_or(false))
                .build();
            let (me, st2, all) = (self.clone(), st.clone(), cmds.clone());
            term.connect_active_notify(move |r| {
                let mut v = (*all).clone();
                if let Some(o) = v[i].as_object_mut() {
                    if r.is_active() {
                        o.insert("terminal".into(), json!(true));
                    } else {
                        o.shift_remove("terminal");
                    }
                }
                me.change(&st2, json!(v));
                me.rebuild_later();
            });
            sub.add_row(&term);
            let del = remove_button();
            sub.add_suffix(&del);
            let (me, st2, all) = (self.clone(), st.clone(), cmds.clone());
            del.connect_clicked(move |_| {
                let mut v = (*all).clone();
                v.remove(i);
                me.change(&st2, json!(v));
                me.rebuild_later();
            });
            row.add_row(&sub);
        }
        let add_row = adw::ActionRow::builder().title("Add a command").build();
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        add_row.add_suffix(&add);
        add_row.set_activatable_widget(Some(&add));
        let (me, st2, all) = (self.clone(), st.clone(), cmds.clone());
        add.connect_clicked(move |_| {
            let mut v = (*all).clone();
            v.push(json!({ "label": "New command", "command": "notify-send 'New command'" }));
            me.expanded
                .borrow_mut()
                .insert(format!("{}#{}", st2.key, v.len() - 1));
            me.change(&st2, json!(v));
            me.rebuild_later();
        });
        row.add_row(&add_row);
        row.upcast()
    }

    fn provider_dialog(self: &Rc<Self>, anchor: &gtk::Button, id: &str) {
        let key = format!("palette.provider.{id}.settings");
        let Some(st) = self.ctx.borrow().find(&key) else {
            return;
        };
        let (v, _) = self.ctx.borrow().get(&st);
        let (editor, buffer) = json_editor(&v);
        editor.set_size_request(460, 220);
        let dialog = adw::AlertDialog::new(
            Some(&format!("{id} settings")),
            Some(
                "Settings this palette source receives, as a JSON object. \"enabled\" is the switch.",
            ),
        );
        dialog.set_extra_child(Some(&editor));
        dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        let me = self.clone();
        dialog.connect_response(None, move |_, r| {
            if r != "save" {
                return;
            }
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            match serde_json::from_str::<Value>(&text) {
                Ok(v) => {
                    me.change(&st, v);
                    me.rebuild_later();
                }
                Err(e) => me.toast(&format!("Not valid JSON: {e}")),
            }
        });
        dialog.present(Some(anchor));
    }

    /// Re-read the files if something else changed them (the shell, the bar
    /// widget, a hand edit), and redraw.
    fn refresh_if_changed(self: &Rc<Self>) {
        let changed = {
            let ctx = self.ctx.borrow();
            let disk = |p: std::path::PathBuf| std::fs::read_to_string(p).unwrap_or_default();
            disk(ctx.paths.rice()) != ctx.rice.text
                || disk(ctx.paths.shell()) != ctx.shell.text
                || disk(ctx.paths.palette()) != ctx.palette.text
        };
        if changed {
            if let Err(e) = self.ctx.borrow_mut().reload() {
                self.toast(&format!("{e:#}"));
            }
            self.show(self.section.get(), true);
        }
    }
}

fn file_name(f: FileId) -> &'static str {
    match f {
        FileId::Rice => "rice.json",
        FileId::Shell => "shell.json",
        FileId::Palette => "jaf-palette.json",
    }
}

fn group_of(st: &Setting) -> (&'static str, Option<&'static str>) {
    let k = st.key.as_str();
    match st.section {
        Section::Windows => match k {
            "windows.glow" | "windows.glowRange" | "windows.glowStrength" => ("Glow", None),
            "windows.spin"
            | "windows.spinSeconds"
            | "windows.spinOnBattery"
            | "windows.gridHideBorder" => ("Border", None),
            _ => ("Windows", None),
        },
        Section::Shape => match k {
            "shape.corners" | "shape.size" => ("Corners", None),
            "shape.shadow" | "shape.shadowOffset" | "shape.halftone" => ("Shadow", None),
            _ => ("Border", None),
        },
        Section::BarFrame => {
            if k.starts_with("frame.") {
                (
                    "Frame",
                    Some("The thin frame round every screen that the bar flows into."),
                )
            } else {
                ("Bar", None)
            }
        }
        Section::Drawers => {
            if matches!(st.kind, Kind::Action(_)) {
                ("Try it", None)
            } else if k.starts_with("zen.") && !matches!(st.kind, Kind::Action(_)) {
                (
                    "In zen",
                    Some(
                        "On a zen workspace (Super+Z everywhere, Super+Shift+Z for one) that has an app, the bar and frame fold away and these take over. bar peeks the bar; bar-dashboard is the bar, then the dashboard if the pointer stays; auto is the bar's edge peeking the bar and the rest as outside zen.",
                    ),
                )
            } else if k.starts_with("zones.") {
                (
                    "Outside zen",
                    Some(
                        "What each edge and corner does where zen isn't on, and on a zen workspace with no app (the home screen). Drawers open in their own place; \"command\" runs that zone's line under Commands. Zones never sit over the bar or on an edge that borders another screen, and each also works from a key: omarchy-shell jaf.frame zone top-left.",
                    ),
                )
            } else if matches!(
                k,
                "drawers.hoverDelay"
                    | "drawers.closeDelay"
                    | "drawers.hotCorner"
                    | "drawers.topSpan"
                    | "drawers.edgeSpan"
            ) {
                ("Feel", None)
            } else {
                (
                    "Drawers",
                    Some(
                        "Panels that slide out of the frame. Which edge or corner opens them is set above.",
                    ),
                )
            }
        }
        Section::Rail => {
            if k.starts_with("rail.show.") {
                (
                    "Show on the rail",
                    Some("Widgets kept off the side rail still show on a top or bottom bar."),
                )
            } else {
                ("Rail", Some("The bar as a side rail (left or right edge)."))
            }
        }
        Section::Palette => match k {
            "palette.projectRoots" | "palette.machineProjectRoots" => ("Projects", None),
            "palette.aliases" => ("Aliases", None),
            "palette.commands" => ("Your commands", None),
            _ if matches!(st.kind, Kind::Provider) => (
                "Sources",
                Some(
                    "What the palette searches. Your own go in ~/.config/omarchy/extensions/palette.",
                ),
            ),
            _ => (
                "General",
                Some("The command palette, Super+Space. It reloads its settings on save."),
            ),
        },
    }
}

fn decimals(step: f64) -> u32 {
    let mut d = 0;
    let mut s = step;
    while d < 4 && (s - s.round()).abs() > 1e-9 {
        s *= 10.0;
        d += 1;
    }
    d
}

fn num(st: &Setting, x: f64) -> Value {
    match st.kind {
        Kind::Int { .. } => json!(x.round() as i64),
        _ => json!(x),
    }
}

fn remove_button() -> gtk::Button {
    gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text("Remove")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build()
}

fn json_editor(v: &Value) -> (gtk::ScrolledWindow, gtk::TextBuffer) {
    let buffer = gtk::TextBuffer::new(None);
    buffer.set_text(&serde_json::to_string_pretty(v).unwrap_or_default());
    let view = gtk::TextView::builder()
        .buffer(&buffer)
        .monospace(true)
        .top_margin(6)
        .bottom_margin(6)
        .left_margin(8)
        .right_margin(8)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&view)
        .min_content_height(140)
        .build();
    scroll.add_css_class("card");
    (scroll, buffer)
}

fn scroll_of(bin: &adw::Bin) -> Option<gtk::Adjustment> {
    bin.child()?
        .first_child()
        .and_downcast::<gtk::ScrolledWindow>()
        .map(|s| s.vadjustment())
}

/// Run a command without waiting; reaped when it exits.
fn spawn(argv: &[&str]) {
    let args: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
    if let Ok(p) = gio::Subprocess::newv(
        &args,
        gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE,
    ) {
        p.wait_async(gio::Cancellable::NONE, |_| {});
    }
}

// The theme's gtk.css, reloaded whenever the gtk-colors hook rewrites it on a
// theme switch (as jaf-widgets does). Added above the copy GTK read at startup.
fn watch_theme() {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let path = home.join(".config/gtk-4.0/gtk.css");
    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );
    let load = {
        let (provider, path) = (provider.clone(), path.clone());
        move || provider.load_from_string(&std::fs::read_to_string(&path).unwrap_or_default())
    };
    load();
    if let Ok(monitor) =
        gio::File::for_path(&path).monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
    {
        monitor.connect_changed(move |_, _, _, event| {
            if matches!(
                event,
                gio::FileMonitorEvent::ChangesDoneHint
                    | gio::FileMonitorEvent::Created
                    | gio::FileMonitorEvent::Deleted
            ) {
                load();
            }
        });
        THEME_WATCH.with(|w| *w.borrow_mut() = Some(monitor));
    }
}

fn build(gapp: &adw::Application) {
    if let Some(win) = gapp.active_window() {
        win.present();
        return;
    }
    let start = START
        .with(|t| t.borrow_mut().take())
        .unwrap_or(Section::Windows);
    watch_theme();
    let ctx = match Ctx::load(Paths::from_env(), files::hostname()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("jaf-rice: {e:#}");
            gapp.quit();
            return;
        }
    };
    let host = ctx.host.clone();

    let sidebar = gtk::ListBox::builder()
        .css_classes(["navigation-sidebar"])
        .selection_mode(gtk::SelectionMode::Single)
        .build();
    for s in Section::ALL {
        let label = gtk::Label::builder()
            .label(s.title())
            .xalign(0.0)
            .margin_top(4)
            .margin_bottom(4)
            .margin_start(6)
            .build();
        sidebar.append(&label);
    }
    let app = Rc::new(App {
        ctx: RefCell::new(ctx),
        undo: RefCell::new(Vec::new()),
        toasts: adw::ToastOverlay::new(),
        content: adw::Bin::new(),
        section: Cell::new(Section::Windows),
        apply_src: RefCell::new(None),
        expanded: RefCell::new(HashSet::new()),
        sidebar: sidebar.clone(),
    });
    app.toasts.set_child(Some(&app.content));

    {
        let app = app.clone();
        sidebar.connect_row_selected(move |_, row| {
            if let Some(r) = row
                && let Some(s) = Section::ALL.get(r.index() as usize)
            {
                app.show(*s, false);
            }
        });
    }

    // Header: scope for the window-look settings, and undo.
    let scope = gtk::DropDown::from_strings(&["All machines", &format!("This machine ({host})")]);
    scope.set_tooltip_text(Some("Where window-look changes (rice.json) go"));
    {
        let app = app.clone();
        scope.connect_selected_notify(move |d| {
            app.ctx.borrow_mut().machine_scope = d.selected() == 1;
            app.show(app.section.get(), true);
        });
    }
    let undo = gtk::Button::builder()
        .icon_name("edit-undo-symbolic")
        .tooltip_text("Undo (Ctrl+Z)")
        .action_name("win.undo")
        .build();

    let side_header = adw::HeaderBar::new();
    let side_view = adw::ToolbarView::new();
    side_view.add_top_bar(&side_header);
    side_view.set_content(Some(
        &gtk::ScrolledWindow::builder().child(&sidebar).build(),
    ));
    let side_page = adw::NavigationPage::new(&side_view, "Rice");

    let main_header = adw::HeaderBar::new();
    main_header.pack_start(&undo);
    main_header.pack_end(&scope);
    let main_view = adw::ToolbarView::new();
    main_view.add_top_bar(&main_header);
    main_view.set_content(Some(&app.toasts));
    let main_page = adw::NavigationPage::new(&main_view, "Settings");

    let split = adw::NavigationSplitView::new();
    split.set_sidebar(Some(&side_page));
    split.set_content(Some(&main_page));
    split.set_min_sidebar_width(170.0);
    split.set_max_sidebar_width(210.0);

    let win = adw::ApplicationWindow::builder()
        .application(gapp)
        .title("Rice")
        .default_width(900)
        .default_height(640)
        .content(&split)
        .build();
    // Narrow windows collapse the sidebar into a back button.
    let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        560.0,
        adw::LengthUnit::Sp,
    ));
    bp.add_setter(&split, "collapsed", Some(&true.to_value()));
    win.add_breakpoint(bp);
    {
        let split2 = split.clone();
        sidebar.connect_row_activated(move |_, _| split2.set_show_content(true));
    }

    let undo_action = gio::SimpleAction::new("undo", None);
    {
        let app = app.clone();
        undo_action.connect_activate(move |_, _| app.undo());
    }
    win.add_action(&undo_action);

    {
        let app = app.clone();
        win.connect_is_active_notify(move |w| {
            if w.is_active() {
                app.refresh_if_changed();
            }
        });
    }

    let idx = Section::ALL.iter().position(|s| *s == start).unwrap_or(0) as i32;
    app.sidebar
        .select_row(app.sidebar.row_at_index(idx).as_ref());
    win.present();
}
