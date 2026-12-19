//! "Add to Google Calendar…": a small dialog that creates an event in the
//! signed-in user's primary Google Calendar.

use adw::prelude::*;
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate, NaiveTime, TimeZone, Timelike};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::google_calendar::{self as gcal, Event, When};
use crate::list_window::Panel;

const DURATIONS: &[(&str, i64)] = &[
    ("15 minutes", 15),
    ("30 minutes", 30),
    ("45 minutes", 45),
    ("1 hour", 60),
    ("1½ hours", 90),
    ("2 hours", 120),
    ("3 hours", 180),
    ("4 hours", 240),
    ("All afternoon (5 hours)", 300),
];
const DEFAULT_DURATION: u32 = 3; // 1 hour

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    gio::spawn_blocking(f).await.ok()
}

fn open_uri(uri: &str, parent: Option<&impl IsA<gtk::Window>>) {
    gtk::UriLauncher::new(uri).launch(parent, gio::Cancellable::NONE, |res| {
        if let Err(e) = res {
            eprintln!("devsticky: opening the browser failed: {e}");
        }
    });
}

fn glib_to_naive(d: &glib::DateTime) -> NaiveDate {
    NaiveDate::from_ymd_opt(d.year(), d.month() as u32, d.day_of_month() as u32)
        .unwrap_or_else(|| Local::now().date_naive())
}

fn date_label(d: NaiveDate) -> String {
    d.format("%a, %-d %b %Y").to_string()
}

/// A date row: shows the date, a calendar pops up to change it.
struct DatePicker {
    row: adw::ActionRow,
    date: Rc<Cell<NaiveDate>>,
}

impl DatePicker {
    fn new(title: &str, initial: NaiveDate, on_change: impl Fn(NaiveDate) + 'static) -> Self {
        let date = Rc::new(Cell::new(initial));
        let calendar = gtk::Calendar::new();
        if let Ok(d) = glib::DateTime::from_local(
            initial.year(),
            initial.month() as i32,
            initial.day() as i32,
            12,
            0,
            0.0,
        ) {
            calendar.select_day(&d);
        }
        let popover = gtk::Popover::builder().child(&calendar).build();
        let button = gtk::MenuButton::builder()
            .label(date_label(initial))
            .popover(&popover)
            .valign(gtk::Align::Center)
            .build();
        let (d, b, p) = (date.clone(), button.clone(), popover.clone());
        calendar.connect_day_selected(move |c| {
            let picked = glib_to_naive(&c.date());
            d.set(picked);
            b.set_label(&date_label(picked));
            p.popdown();
            on_change(picked);
        });
        let row = adw::ActionRow::builder().title(title).build();
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));
        Self { row, date }
    }

    fn set(&self, d: NaiveDate) {
        self.date.set(d);
        if let Some(b) = self.row.activatable_widget().and_downcast::<gtk::MenuButton>() {
            b.set_label(&date_label(d));
            if let Some(c) = b.popover().and_then(|p| p.child()).and_downcast::<gtk::Calendar>()
                && let Ok(g) = glib::DateTime::from_local(d.year(), d.month() as i32, d.day() as i32, 12, 0, 0.0)
            {
                c.select_day(&g);
            }
        }
    }
}

fn time_spin(max: f64, value: u32, step: f64) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(0.0, max, step);
    spin.set_value(value as f64);
    spin.set_wrap(true);
    spin.set_numeric(true);
    spin.set_width_chars(2);
    spin.set_orientation(gtk::Orientation::Vertical);
    spin.set_valign(gtk::Align::Center);
    // Always two digits: 09:05.
    spin.connect_output(|s| {
        s.set_text(&format!("{:02}", s.value() as u32));
        glib::Propagation::Stop
    });
    spin
}

/// `token` is a Wayland activation token, see [`Panel::show`].
pub fn show(panel: &Panel, token: Option<&str>) {
    panel.show(token);
    let parent = panel.window.clone();

    // Defaults: today, at the next full hour (tomorrow 09:00 late in the evening).
    let now = Local::now();
    let (mut day, mut hour) = (now.date_naive(), now.hour() + 1);
    if hour > 21 {
        day = day.succ_opt().unwrap_or(day);
        hour = 9;
    }

    // ---- account
    let account_row = adw::ActionRow::builder()
        .title("Google account")
        .subtitle("Checking…")
        .build();
    let sign_btn = gtk::Button::builder()
        .label("Sign In")
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    account_row.add_suffix(&sign_btn);
    let account_group = adw::PreferencesGroup::new();
    account_group.add(&account_row);

    // ---- event
    let title_row = adw::EntryRow::builder().title("Title").build();
    let location_row = adw::EntryRow::builder().title("Location (optional)").build();
    let event_group = adw::PreferencesGroup::new();
    event_group.add(&title_row);
    event_group.add(&location_row);

    // ---- when
    let all_day = adw::SwitchRow::builder().title("All day").build();
    let end_picker = Rc::new(DatePicker::new("Ends", day, |_| {}));
    let ep = end_picker.clone();
    let start_picker = Rc::new(DatePicker::new("Date", day, move |d| {
        // Keep the all-day end on or after the start.
        if ep.date.get() < d {
            ep.set(d);
        }
    }));

    let hour_spin = time_spin(23.0, hour, 1.0);
    let minute_spin = time_spin(55.0, 0, 5.0);
    let time_box = gtk::Box::builder().spacing(4).valign(gtk::Align::Center).build();
    time_box.append(&hour_spin);
    time_box.append(&gtk::Label::new(Some(":")));
    time_box.append(&minute_spin);
    let time_row = adw::ActionRow::builder().title("Starts at").build();
    time_row.add_suffix(&time_box);

    let names: Vec<&str> = DURATIONS.iter().map(|(n, _)| *n).collect();
    let duration_row = adw::ComboRow::builder()
        .title("Duration")
        .model(&gtk::StringList::new(&names))
        .selected(DEFAULT_DURATION)
        .build();

    let when_group = adw::PreferencesGroup::builder().title("When").build();
    when_group.add(&all_day);
    when_group.add(&start_picker.row);
    when_group.add(&time_row);
    when_group.add(&duration_row);
    when_group.add(&end_picker.row);
    end_picker.row.set_visible(false);
    let (t, d, e) = (time_row.clone(), duration_row.clone(), end_picker.row.clone());
    all_day.connect_active_notify(move |s| {
        t.set_visible(!s.is_active());
        d.set_visible(!s.is_active());
        e.set_visible(s.is_active());
    });

    // ---- details
    let details = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(8)
        .right_margin(8)
        .accepts_tab(false)
        .build();
    let details_scroll = gtk::ScrolledWindow::builder()
        .child(&details)
        .min_content_height(90)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .css_classes(["card"])
        .build();
    let details_group = adw::PreferencesGroup::builder().title("Details (optional)").build();
    details_group.add(&details_scroll);

    // ---- layout
    let page = adw::PreferencesPage::new();
    page.add(&account_group);
    page.add(&event_group);
    page.add(&when_group);
    page.add(&details_group);

    let add_btn = gtk::Button::builder()
        .label("Add")
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let cancel_btn = gtk::Button::builder().label("Cancel").build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel_btn);
    header.pack_end(&add_btn);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&toolbar));

    let dialog = adw::Dialog::builder()
        .title("Add to Google Calendar")
        .content_width(440)
        .content_height(640)
        .child(&toasts)
        .build();
    dialog.set_default_widget(Some(&add_btn));

    let d = dialog.clone();
    cancel_btn.connect_clicked(move |_| {
        d.close();
    });

    if !gcal::is_configured() {
        account_row.set_subtitle("Google sign-in isn't set up in this build of DevSticky");
        sign_btn.set_visible(false);
        dialog.present(Some(&parent));
        return;
    }

    // ---- account state
    let signed_in = Rc::new(Cell::new(false));
    let pending_cancel: Rc<RefCell<Option<Arc<AtomicBool>>>> = Rc::default();
    let set_account = {
        let (row, btn, add, title, signed_in) = (
            account_row.clone(),
            sign_btn.clone(),
            add_btn.clone(),
            title_row.clone(),
            signed_in.clone(),
        );
        Rc::new(move |account: Option<String>| {
            signed_in.set(account.is_some());
            btn.set_sensitive(true);
            match account {
                Some(a) => {
                    row.set_subtitle(&a);
                    btn.set_label("Sign Out");
                    btn.remove_css_class("suggested-action");
                }
                None => {
                    row.set_subtitle("Not signed in");
                    btn.set_label("Sign In");
                    btn.add_css_class("suggested-action");
                }
            }
            add.set_sensitive(account_ready(&title, account_is_set(&btn)));
        })
    };
    fn account_is_set(btn: &gtk::Button) -> bool {
        btn.label().as_deref() == Some("Sign Out")
    }
    fn account_ready(title: &adw::EntryRow, signed_in: bool) -> bool {
        signed_in && !title.text().trim().is_empty()
    }

    let (add, btn) = (add_btn.clone(), sign_btn.clone());
    title_row.connect_changed(move |t| add.set_sensitive(account_ready(t, account_is_set(&btn))));

    let sa = set_account.clone();
    glib::spawn_future_local(async move {
        let account = blocking(gcal::signed_in_account).await.flatten();
        sa(account);
    });

    // Sign in / out / cancel waiting.
    let (sa, row, t, par, pc, signed) = (
        set_account.clone(),
        account_row.clone(),
        toasts.clone(),
        parent.clone(),
        pending_cancel.clone(),
        signed_in.clone(),
    );
    sign_btn.connect_clicked(move |btn| {
        if let Some(flag) = pc.borrow_mut().take() {
            // Waiting for the browser: this is the Cancel button.
            flag.store(true, Ordering::Relaxed);
            return;
        }
        let sa = sa.clone();
        if signed.get() {
            btn.set_sensitive(false);
            glib::spawn_future_local(async move {
                blocking(gcal::sign_out).await;
                sa(None);
            });
            return;
        }
        let pending = match gcal::begin_sign_in() {
            Ok(p) => p,
            Err(e) => {
                t.add_toast(adw::Toast::new(&format!("Sign-in failed: {e}")));
                return;
            }
        };
        open_uri(&pending.auth_url, Some(&par));
        let flag = Arc::new(AtomicBool::new(false));
        *pc.borrow_mut() = Some(flag.clone());
        row.set_subtitle("Finish signing in, in your browser…");
        btn.set_label("Cancel");
        btn.remove_css_class("suggested-action");
        let (t, pc) = (t.clone(), pc.clone());
        glib::spawn_future_local(async move {
            let result = blocking(move || pending.finish(&flag))
                .await
                .unwrap_or_else(|| Err(anyhow::anyhow!("sign-in crashed")));
            pc.borrow_mut().take();
            match result {
                Ok(account) => {
                    sa(Some(account));
                    crate::bring_to_front();
                }
                Err(e) => {
                    sa(None);
                    if e.to_string() != "sign-in cancelled" {
                        eprintln!("devsticky: Google sign-in failed: {e:#}");
                        t.add_toast(
                            adw::Toast::builder().title(format!("Sign-in failed: {e}")).timeout(10).build(),
                        );
                    }
                }
            }
        });
    });

    // A dialog closed mid-sign-in stops waiting for the browser.
    let pc = pending_cancel.clone();
    dialog.connect_closed(move |_| {
        if let Some(flag) = pc.borrow_mut().take() {
            flag.store(true, Ordering::Relaxed);
        }
    });

    // ---- add
    let (dlg, t, panel, sa) = (dialog.clone(), toasts.clone(), panel.clone(), set_account.clone());
    let sp = start_picker.clone();
    add_btn.connect_clicked(move |btn| {
        let title = title_row.text().trim().to_string();
        if title.is_empty() {
            return;
        }
        let when = if all_day.is_active() {
            let (start, end) = (sp.date.get(), end_picker.date.get());
            if end < start {
                t.add_toast(adw::Toast::new("The end date is before the start date"));
                return;
            }
            When::AllDay { start, end }
        } else {
            let time = NaiveTime::from_hms_opt(hour_spin.value() as u32, minute_spin.value() as u32, 0)
                .unwrap_or_default();
            let Some(start) = Local.from_local_datetime(&sp.date.get().and_time(time)).earliest() else {
                t.add_toast(adw::Toast::new("That time doesn't exist here (clock change)"));
                return;
            };
            let minutes = DURATIONS[(duration_row.selected() as usize).min(DURATIONS.len() - 1)].1;
            When::Timed { start, end: start + ChronoDuration::minutes(minutes) }
        };
        let buf = details.buffer();
        let event = Event {
            title,
            description: buf.text(&buf.start_iter(), &buf.end_iter(), false).to_string(),
            location: location_row.text().trim().to_string(),
            when,
        };
        btn.set_sensitive(false);
        btn.set_label("Adding…");
        let (btn, dlg, t, panel, sa) = (btn.clone(), dlg.clone(), t.clone(), panel.clone(), sa.clone());
        glib::spawn_future_local(async move {
            let ev = event.clone();
            let result = blocking(move || gcal::create_event(&ev))
                .await
                .unwrap_or_else(|| Err(anyhow::anyhow!("adding the event crashed")));
            btn.set_label("Add");
            btn.set_sensitive(true);
            match result {
                Ok(link) => {
                    dlg.close();
                    let toast = adw::Toast::builder()
                        .title(format!("Added “{}” to Google Calendar", event.title))
                        .button_label("Open")
                        .timeout(6)
                        .build();
                    let w = panel.window.clone();
                    toast.connect_button_clicked(move |_| open_uri(&link, Some(&w)));
                    panel.add_toast(&toast);
                }
                Err(e) => {
                    eprintln!("devsticky: adding the event failed: {e:#}");
                    if e.to_string().contains("wasn't given access") {
                        sa(None); // signed out: show Sign In again
                    }
                    t.add_toast(adw::Toast::builder().title(format!("Couldn't add: {e}")).timeout(8).build());
                }
            }
        });
    });

    dialog.present(Some(&parent));
}
