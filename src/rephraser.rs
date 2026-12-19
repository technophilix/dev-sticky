//! The Rephraser window: text in, Formal / Academic toggle, Convert, text out.

use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;

use crate::rephrase::{self, Mode, PROVIDERS};
use crate::settings;

/// Runs `f` on a worker thread (keychain and network calls block).
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    gio::spawn_blocking(f).await.ok()
}

fn text_of(view: &gtk::TextView) -> String {
    let b = view.buffer();
    b.text(&b.start_iter(), &b.end_iter(), false).to_string()
}

fn text_area(placeholder_hint: &str, editable: bool) -> (gtk::TextView, gtk::ScrolledWindow) {
    let view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .editable(editable)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(10)
        .right_margin(10)
        .accepts_tab(false)
        .build();
    view.update_property(&[gtk::accessible::Property::Label(placeholder_hint)]);
    let scroller = gtk::ScrolledWindow::builder()
        .child(&view)
        .vexpand(true)
        .min_content_height(140)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .css_classes(["card"])
        .build();
    (view, scroller)
}

fn heading(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .css_classes(["heading"])
        .build()
}

/// Opens the Rephraser, or brings the open one to the front. `token` is a Wayland
/// activation token, needed when opening from the tray so the window gets focus.
pub fn show(app: &adw::Application, token: Option<&str>) {
    thread_local! {
        static OPEN: RefCell<glib::WeakRef<adw::ApplicationWindow>> = RefCell::default();
    }
    let window = OPEN.with(|o| o.borrow().upgrade()).unwrap_or_else(|| {
        let window = build(app);
        OPEN.with(|o| o.borrow().set(Some(&window)));
        // A closed window must never be shown again: it can't be closed a second time.
        window.connect_destroy(|_| OPEN.with(|o| o.borrow().set(None)));
        window
    });
    if let Some(t) = token {
        window.set_startup_id(t);
    }
    window.present();
    crate::bring_to_front();
}

fn build(app: &adw::Application) -> adw::ApplicationWindow {
    // Mode toggle: two linked toggle buttons acting as one switch.
    let formal = gtk::ToggleButton::builder().label("Formal").active(true).build();
    let academic = gtk::ToggleButton::builder().label("Academic").group(&formal).build();
    let modes = gtk::Box::builder().css_classes(["linked"]).build();
    modes.append(&formal);
    modes.append(&academic);
    formal.set_tooltip_text(Some("Professional English for emails, letters and reports"));
    academic.set_tooltip_text(Some("Scholarly English for papers, theses and assignments"));

    let settings_btn = gtk::Button::builder()
        .icon_name("emblem-system-symbolic")
        .tooltip_text("Rephraser Settings (AI model and API key)")
        .build();

    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&modes));
    header.pack_end(&settings_btn);

    let (input, input_scroll) = text_area("Your text", true);
    let (output, output_scroll) = text_area("Result", true);

    let convert = gtk::Button::builder()
        .label("Convert")
        .css_classes(["suggested-action", "pill"])
        .tooltip_text(format!("Convert ({}Enter)", crate::PRIMARY))
        .build();
    let spinner = gtk::Spinner::builder().spinning(true).visible(false).build();
    let clear = gtk::Button::builder().label("Clear").css_classes(["pill"]).build();
    let actions = gtk::Box::builder()
        .spacing(12)
        .halign(gtk::Align::Center)
        .build();
    actions.append(&clear);
    actions.append(&convert);
    actions.append(&spinner);

    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy result")
        .css_classes(["flat"])
        .sensitive(false)
        .build();
    let result_head = gtk::Box::builder().spacing(6).build();
    let result_label = heading("Result");
    result_label.set_hexpand(true);
    result_head.append(&result_label);
    result_head.append(&copy);

    let provider_note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label", "caption"])
        .build();

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&heading("Your text"));
    content.append(&input_scroll);
    content.append(&actions);
    content.append(&result_head);
    content.append(&output_scroll);
    content.append(&provider_note);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&content));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&toolbar));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Rephraser")
        .default_width(560)
        .default_height(620)
        .content(&toasts)
        .build();

    let refresh_note = {
        let provider_note = provider_note.clone();
        move || {
            let s = settings::load();
            let p = rephrase::provider(&s.rephrase_provider);
            let model = s.rephrase_models.get(p.id).filter(|m| !m.is_empty());
            provider_note.set_label(&format!(
                "Using {} · {}. Your text is sent to this service only when you click Convert.",
                p.name.split(" (").next().unwrap_or(p.name),
                model.map(String::as_str).unwrap_or(p.default_model)
            ));
        }
    };
    refresh_note();

    // Convert. The button, toasts and window are held weakly: they own this closure,
    // so strong references would keep the window alive after it is closed.
    let busy = Rc::new(std::cell::Cell::new(false));
    let do_convert = {
        let (input, output, convert, spinner, copy, toasts, academic, window, busy) = (
            input.clone(),
            output.clone(),
            convert.downgrade(),
            spinner.clone(),
            copy.downgrade(),
            toasts.downgrade(),
            academic.clone(),
            window.downgrade(),
            busy.clone(),
        );
        Rc::new(move || {
            if busy.get() {
                return;
            }
            let (Some(convert), Some(copy), Some(toasts)) =
                (convert.upgrade(), copy.upgrade(), toasts.upgrade())
            else {
                return;
            };
            let text = text_of(&input);
            if text.trim().is_empty() {
                toasts.add_toast(adw::Toast::new("Type or paste some text first"));
                input.grab_focus();
                return;
            }
            let mode = if academic.is_active() { Mode::Academic } else { Mode::Formal };
            let s = settings::load();
            let p = rephrase::provider(&s.rephrase_provider);
            let model = s.rephrase_models.get(p.id).cloned().unwrap_or_default();
            busy.set(true);
            convert.set_sensitive(false);
            spinner.set_visible(true);
            let (output, convert, spinner, copy, toasts, window, busy) = (
                output.clone(),
                convert.clone(),
                spinner.clone(),
                copy.clone(),
                toasts.clone(),
                window.clone(),
                busy.clone(),
            );
            let model_was = model.clone();
            glib::spawn_future_local(async move {
                let result = blocking(move || {
                    let key = crate::secrets::get(&rephrase::key_name(p.id)).unwrap_or_default();
                    rephrase::rephrase(p, &model, &key, mode, &text)
                })
                .await
                .unwrap_or_else(|| Err(anyhow::anyhow!("the rephraser crashed")));
                busy.set(false);
                convert.set_sensitive(true);
                spinner.set_visible(false);
                match result {
                    Ok(reply) => {
                        output.buffer().set_text(&reply.text);
                        copy.set_sensitive(true);
                        if let Some(new_model) = reply.switched_to {
                            // The old model was retired: remember the working one.
                            let mut s = settings::load();
                            s.rephrase_models.insert(p.id.to_string(), new_model.clone());
                            settings::save(&s);
                            toasts.add_toast(adw::Toast::new(&format!(
                                "{model_used} is no longer available; switched to {new_model}",
                                model_used = if model_was.is_empty() { p.default_model } else { &model_was }
                            )));
                            if let Some(w) = window.upgrade() {
                                ActionGroupExt::activate_action(&w, "refresh-note", None);
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("devsticky: rephrasing failed: {e:#}");
                        let toast = adw::Toast::builder()
                            .title(format!("Couldn't convert: {e}"))
                            .timeout(8)
                            .build();
                        if e.to_string().contains("Settings") {
                            toast.set_button_label(Some("Settings"));
                            let w = window.clone();
                            toast.connect_button_clicked(move |_| {
                                if let Some(w) = w.upgrade() {
                                    ActionGroupExt::activate_action(&w, "settings", None);
                                }
                            });
                        }
                        toasts.add_toast(toast);
                    }
                }
            });
        })
    };
    let f = do_convert.clone();
    convert.connect_clicked(move |_| f());

    // Ctrl/⌘+Enter converts from anywhere in the window.
    let keys = gtk::ShortcutController::new();
    keys.set_scope(gtk::ShortcutScope::Managed);
    let f = do_convert.clone();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("<Primary>Return"),
        Some(gtk::CallbackAction::new(move |_, _| {
            f();
            glib::Propagation::Stop
        })),
    ));
    window.add_controller(keys);

    let (i, o, c) = (input.clone(), output.clone(), copy.clone());
    clear.connect_clicked(move |_| {
        i.buffer().set_text("");
        o.buffer().set_text("");
        c.set_sensitive(false);
        i.grab_focus();
    });

    let c = copy.downgrade();
    output.buffer().connect_changed(move |b| {
        if let Some(c) = c.upgrade() {
            c.set_sensitive(b.char_count() > 0);
        }
    });
    let (o, t) = (output.clone(), toasts.downgrade());
    copy.connect_clicked(move |btn| {
        btn.clipboard().set_text(&text_of(&o));
        if let Some(t) = t.upgrade() {
            t.add_toast(adw::Toast::new("Copied"));
        }
    });

    let refresh = Rc::new(refresh_note);
    let note_action = gio::SimpleAction::new("refresh-note", None);
    let r = refresh.clone();
    note_action.connect_activate(move |_, _| r());
    window.add_action(&note_action);

    // Settings.
    let settings_action = gio::SimpleAction::new("settings", None);
    let w = window.downgrade();
    settings_action.connect_activate(move |_, _| {
        if let Some(w) = w.upgrade() {
            let r = refresh.clone();
            show_settings(&w, move || r());
        }
    });
    window.add_action(&settings_action);
    settings_btn.set_action_name(Some("win.settings"));

    // First run: no key yet for the chosen provider, so open the settings.
    let w = window.downgrade();
    glib::spawn_future_local(async move {
        let p = rephrase::provider(&settings::load().rephrase_provider);
        let has_key = blocking(move || crate::secrets::get(&rephrase::key_name(p.id)).is_some())
            .await
            .unwrap_or(true);
        if !has_key && let Some(w) = w.upgrade() {
            ActionGroupExt::activate_action(&w, "settings", None);
        }
    });

    input.grab_focus();
    window
}

/// Provider, model and API key. Saved when the dialog closes; `on_saved` runs after.
fn show_settings(parent: &adw::ApplicationWindow, on_saved: impl Fn() + 'static) {
    let s = settings::load();
    let current = rephrase::provider(&s.rephrase_provider);

    let names: Vec<&str> = PROVIDERS.iter().map(|p| p.name).collect();
    let provider_row = adw::ComboRow::builder()
        .title("AI service")
        .model(&gtk::StringList::new(&names))
        .selected(PROVIDERS.iter().position(|p| p.id == current.id).unwrap_or(0) as u32)
        .build();

    let model_row = adw::EntryRow::builder().title("Model").build();
    let suggestions = gtk::MenuButton::builder()
        .icon_name("view-list-symbolic")
        .tooltip_text("Suggested free models")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    model_row.add_suffix(&suggestions);

    let key_row = adw::PasswordEntryRow::builder().title("API key").build();
    let get_key = gtk::LinkButton::builder().label("Get a free API key").build();
    let key_help = adw::ActionRow::builder()
        .title("No key yet?")
        .subtitle("Sign in and create one; it's free. Paste it above.")
        .build();
    key_help.add_suffix(&get_key);

    let group = adw::PreferencesGroup::builder()
        .title("AI model")
        .description(
            "Rephrasing uses an AI service with your own API key. \
             Google Gemini is recommended: its free tier is generous and it writes excellent English.",
        )
        .build();
    group.add(&provider_row);
    group.add(&model_row);
    group.add(&key_row);
    group.add(&key_help);

    let page = adw::PreferencesPage::new();
    page.add(&group);
    let dialog = adw::PreferencesDialog::builder()
        .title("Rephraser Settings")
        .content_width(520)
        .build();
    dialog.add(&page);

    // Keys typed per provider during this dialog, before saving.
    let keys: Rc<RefCell<std::collections::HashMap<&'static str, String>>> = Rc::default();
    let models: Rc<RefCell<std::collections::BTreeMap<String, String>>> =
        Rc::new(RefCell::new(s.rephrase_models.clone()));
    let shown: Rc<std::cell::Cell<&'static str>> = Rc::new(std::cell::Cell::new(current.id));
    // Set while the rows are filled in by code, so that isn't taken as user edits.
    let filling = Rc::new(std::cell::Cell::new(false));
    // Models each provider offers right now, fetched with the key.
    let live: Rc<RefCell<std::collections::HashMap<&'static str, Vec<String>>>> = Rc::default();

    // Fills the rows for provider `p`.
    let load_provider = {
        let live = live.clone();
        let (model_row, key_row, get_key, suggestions, keys, models, shown, filling) = (
            model_row.clone(),
            key_row.clone(),
            get_key.clone(),
            suggestions.clone(),
            keys.clone(),
            models.clone(),
            shown.clone(),
            filling.clone(),
        );
        Rc::new(move |p: &'static rephrase::Provider| {
            shown.set(p.id);
            filling.set(true);
            let model = models.borrow().get(p.id).cloned().filter(|m| !m.is_empty());
            model_row.set_text(model.as_deref().unwrap_or(p.default_model));
            get_key.set_uri(p.key_url);
            match live.borrow().get(p.id) {
                Some(models) => fill_suggestions(&suggestions, models),
                None => {
                    let fallback: Vec<String> = p.suggested_models.iter().map(|m| m.to_string()).collect();
                    fill_suggestions(&suggestions, &fallback);
                }
            }
            let typed = keys.borrow().get(p.id).cloned();
            key_row.set_text(typed.as_deref().unwrap_or(""));
            filling.set(false);
            if let Some(key) = typed.filter(|k| !k.trim().is_empty())
                && !live.borrow().contains_key(p.id)
            {
                fetch_live(p, key, live.clone(), shown.clone(), suggestions.clone());
            } else if !keys.borrow().contains_key(p.id) {
                let (key_row, keys, shown, filling, live, suggestions) = (
                    key_row.clone(),
                    keys.clone(),
                    shown.clone(),
                    filling.clone(),
                    live.clone(),
                    suggestions.clone(),
                );
                glib::spawn_future_local(async move {
                    let stored = blocking(move || crate::secrets::get(&rephrase::key_name(p.id)))
                        .await
                        .flatten()
                        .unwrap_or_default();
                    // Still showing this provider and nothing typed meanwhile.
                    if shown.get() == p.id && !keys.borrow().contains_key(p.id) {
                        keys.borrow_mut().insert(p.id, stored.clone());
                        filling.set(true);
                        key_row.set_text(&stored);
                        filling.set(false);
                        if !stored.is_empty() {
                            fetch_live(p, stored, live, shown, suggestions);
                        }
                    }
                });
            }
        })
    };

    // Opening the suggestions shows the provider's live list once fetched.
    let (k, sh, lv) = (key_row.clone(), shown.clone(), live.clone());
    suggestions.set_create_popup_func(move |btn| {
        let p = rephrase::provider(sh.get());
        if let Some(models) = lv.borrow().get(p.id) {
            fill_suggestions(btn, models);
            return;
        }
        // Not fetched yet (e.g. the key was just typed): fetch for next time.
        fetch_live(p, k.text().to_string(), lv.clone(), sh.clone(), btn.clone());
    });

    let pick = gio::SimpleAction::new("pick-model", Some(glib::VariantTy::STRING));
    let m = model_row.clone();
    pick.connect_activate(move |_, v| {
        if let Some(name) = v.and_then(|v| v.get::<String>()) {
            m.set_text(&name);
        }
    });
    let group_actions = gio::SimpleActionGroup::new();
    group_actions.add_action(&pick);
    dialog.insert_action_group("rephrase", Some(&group_actions));

    // Remember edits before switching provider rows.
    let (k, s2, f) = (keys.clone(), shown.clone(), filling.clone());
    key_row.connect_changed(move |row| {
        if !f.get() {
            k.borrow_mut().insert(s2.get(), row.text().to_string());
        }
    });
    let (m, s2, f) = (models.clone(), shown.clone(), filling.clone());
    model_row.connect_changed(move |row| {
        if f.get() {
            return;
        }
        let p = rephrase::provider(s2.get());
        let text = row.text().trim().to_string();
        // The default is stored as "" so it follows future default changes.
        let value = if text == p.default_model { String::new() } else { text };
        m.borrow_mut().insert(p.id.to_string(), value);
    });

    load_provider(current);
    let lp = load_provider.clone();
    provider_row.connect_selected_notify(move |row| {
        lp(&PROVIDERS[(row.selected() as usize).min(PROVIDERS.len() - 1)]);
    });

    let on_saved = Rc::new(on_saved);
    dialog.connect_closed(move |_| {
        let mut s = settings::load();
        s.rephrase_provider = shown.get().to_string();
        s.rephrase_models = models.borrow().clone();
        settings::save(&s);
        let typed: Vec<(&'static str, String)> =
            keys.borrow().iter().map(|(k, v)| (*k, v.trim().to_string())).collect();
        let on_saved = on_saved.clone();
        glib::spawn_future_local(async move {
            blocking(move || {
                for (id, key) in typed {
                    if let Err(e) = crate::secrets::set(&rephrase::key_name(id), &key) {
                        eprintln!("devsticky: saving the API key failed: {e:#}");
                    }
                }
            })
            .await;
            on_saved();
        });
    });

    dialog.present(Some(parent));
}

/// The model suggestions menu: best first, at most ten.
fn fill_suggestions(button: &gtk::MenuButton, models: &[String]) {
    let menu = gio::Menu::new();
    for (i, m) in models.iter().take(10).enumerate() {
        let label = if i == 0 { format!("{m} (recommended)") } else { m.clone() };
        let item = gio::MenuItem::new(Some(&label), None);
        item.set_action_and_target_value(Some("rephrase.pick-model"), Some(&m.to_variant()));
        menu.append_item(&item);
    }
    button.set_menu_model(Some(&menu));
}

/// Fetches `p`'s current models in the background into `live`, then refreshes
/// `button`'s menu if `p` is still the provider shown.
fn fetch_live(
    p: &'static rephrase::Provider,
    key: String,
    live: Rc<RefCell<std::collections::HashMap<&'static str, Vec<String>>>>,
    shown: Rc<std::cell::Cell<&'static str>>,
    button: gtk::MenuButton,
) {
    if key.trim().is_empty() {
        return;
    }
    glib::spawn_future_local(async move {
        let Some(Ok(models)) = blocking(move || rephrase::list_models(p, &key)).await else {
            return;
        };
        let ranked = rephrase::rank_models(p, &models);
        if ranked.is_empty() {
            return;
        }
        live.borrow_mut().insert(p.id, ranked.clone());
        if shown.get() == p.id {
            fill_suggestions(&button, &ranked);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a display: `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs a display"]
    fn reopened_window_can_be_closed() {
        let app = adw::Application::builder()
            .application_id("io.github.technophilix.DevSticky.Test")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        let checked = Rc::new(std::cell::Cell::new(false));
        let done = checked.clone();
        app.connect_activate(move |app| {
            let (app, done) = (app.clone(), done.clone());
            let hold = app.hold();
            glib::spawn_future_local(async move {
                let pause = || glib::timeout_future(std::time::Duration::from_millis(400));
                for round in 1..=3 {
                    show(&app, None);
                    pause().await;
                    let window = app.windows().first().cloned().expect("the window is open");
                    let weak = window.downgrade();
                    window.close();
                    drop(window);
                    pause().await;
                    assert!(app.windows().is_empty(), "round {round}: still open after closing");
                    assert!(weak.upgrade().is_none(), "round {round}: closed window was kept alive");
                }
                done.set(true);
                drop(hold);
                app.quit();
            });
        });
        app.run_with_args::<&str>(&[]);
        assert!(checked.get());
    }
}
