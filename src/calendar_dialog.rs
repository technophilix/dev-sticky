//! "Add to Google Calendar…": a small dialog that creates an event in the
//! signed-in user's primary Google Calendar.

use adw::prelude::*;
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Weekday};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::google_calendar::{self as gcal, Event, Frequency, Repeat, RepeatEnd, When};
use crate::list_window::Panel;
use crate::settings;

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

/// Reminder choices, in minutes before the start.
type Reminders = &'static [(&'static str, Option<i64>)];
const TIMED_REMINDERS: Reminders = &[
    ("Off", None),
    ("At start time", Some(0)),
    ("5 minutes before", Some(5)),
    ("10 minutes before", Some(10)),
    ("15 minutes before", Some(15)),
    ("30 minutes before", Some(30)),
    ("1 hour before", Some(60)),
    ("2 hours before", Some(120)),
    ("1 day before", Some(24 * 60)),
    ("2 days before", Some(2 * 24 * 60)),
    ("1 week before", Some(7 * 24 * 60)),
];
/// Google counts back from midnight at the start of an all-day event.
const ALL_DAY_REMINDERS: Reminders = &[
    ("Off", None),
    ("Day before at 18:00", Some(6 * 60)),
    ("Day before at 09:00", Some(15 * 60)),
    ("2 days before at 09:00", Some(24 * 60 + 15 * 60)),
    ("1 week before at 09:00", Some(6 * 24 * 60 + 15 * 60)),
];

const REPEATS: &[&str] = &[
    "Does not repeat",
    "Daily",
    "Every weekday (Mon–Fri)",
    "Weekly",
    "Monthly, same date",
    "Monthly, same weekday",
    "Yearly",
];
const WEEK: [(&str, Weekday); 7] = [
    ("Mon", Weekday::Mon),
    ("Tue", Weekday::Tue),
    ("Wed", Weekday::Wed),
    ("Thu", Weekday::Thu),
    ("Fri", Weekday::Fri),
    ("Sat", Weekday::Sat),
    ("Sun", Weekday::Sun),
];

fn combo(title: &str, names: &[&str], selected: u32) -> adw::ComboRow {
    adw::ComboRow::builder()
        .title(title)
        .model(&gtk::StringList::new(names))
        .selected(selected)
        .build()
}

/// A reminder row, set to the choice for `minutes`.
fn reminder_row(title: &str, choices: Reminders, minutes: Option<i64>) -> adw::ComboRow {
    let names: Vec<&str> = choices.iter().map(|(n, _)| *n).collect();
    let selected = choices.iter().position(|(_, m)| *m == minutes).unwrap_or(0);
    combo(title, &names, selected as u32)
}

fn reminder_minutes(row: &adw::ComboRow, choices: Reminders) -> Option<i64> {
    choices.get(row.selected() as usize).and_then(|(_, m)| *m)
}

/// Splits "a@x.com, b@y.com"; `Err` is the first entry that isn't an email address.
fn parse_guests(text: &str) -> Result<Vec<String>, String> {
    text.split([',', ';', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.split_once('@') {
            Some((name, host)) if !name.is_empty() && host.contains('.') && !host.contains('@') => Ok(s.to_string()),
            _ => Err(s.to_string()),
        })
        .collect()
}

/// The "Repeat" group.
struct RepeatPicker {
    group: adw::PreferencesGroup,
    kind: adw::ComboRow,
    interval: adw::SpinRow,
    days_row: adw::ActionRow,
    days: Vec<gtk::ToggleButton>,
    ends: adw::ComboRow,
    until: DatePicker,
    count: adw::SpinRow,
}

impl RepeatPicker {
    fn new(start: NaiveDate) -> Rc<Self> {
        let days_box = gtk::Box::builder()
            .css_classes(["linked"])
            .halign(gtk::Align::Center)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        let days: Vec<_> = WEEK
            .iter()
            .map(|(name, day)| {
                let b = gtk::ToggleButton::builder().label(*name).active(*day == start.weekday()).build();
                days_box.append(&b);
                b
            })
            .collect();
        let days_row = adw::ActionRow::builder().activatable(false).build();
        days_row.set_child(Some(&days_box));
        let picker = Rc::new(Self {
            group: adw::PreferencesGroup::new(),
            kind: combo("Repeat", REPEATS, 0),
            interval: adw::SpinRow::with_range(1.0, 99.0, 1.0),
            days_row,
            days,
            ends: combo("Ends", &["Never", "On a date", "After a number of times"], 0),
            until: DatePicker::new("Last day", start + chrono::Months::new(1), |_| {}),
            count: adw::SpinRow::with_range(2.0, 730.0, 1.0),
        });
        picker.count.set_title("Number of times");
        picker.count.set_value(10.0);
        picker.group.add(&picker.kind);
        picker.group.add(&picker.interval);
        picker.group.add(&picker.days_row);
        picker.group.add(&picker.ends);
        picker.group.add(&picker.until.row);
        picker.group.add(&picker.count);
        for row in [&picker.kind, &picker.ends] {
            let p = Rc::downgrade(&picker);
            row.connect_selected_notify(move |_| {
                if let Some(p) = p.upgrade() {
                    p.update();
                }
            });
        }
        picker.update();
        picker
    }

    /// Shows the rows that matter for what is selected.
    fn update(&self) {
        let (kind, ends) = (self.kind.selected(), self.ends.selected());
        let unit = match kind {
            1 => "days",
            3 => "weeks",
            4 | 5 => "months",
            _ => "years",
        };
        self.interval.set_title(&format!("Repeat every ({unit})"));
        self.interval.set_visible(kind != 0 && kind != 2);
        self.days_row.set_visible(kind == 3);
        self.ends.set_visible(kind != 0);
        self.until.row.set_visible(kind != 0 && ends == 1);
        self.count.set_visible(kind != 0 && ends == 2);
    }

    fn selected_days(&self) -> Vec<Weekday> {
        let on = self.days.iter().zip(WEEK).filter(|(b, _)| b.is_active());
        on.map(|(_, (_, day))| day).collect()
    }

    /// The start date moved: a single chosen weekday moves with it.
    fn start_changed(&self, start: NaiveDate) {
        if self.selected_days().len() <= 1 {
            for (b, (_, day)) in self.days.iter().zip(WEEK) {
                b.set_active(day == start.weekday());
            }
        }
        if self.until.date.get() < start {
            self.until.set(start + chrono::Months::new(1));
        }
    }

    /// `Err` is a message for the user.
    fn value(&self, start: NaiveDate) -> Result<Option<Repeat>, &'static str> {
        let mut interval = self.interval.value() as u32;
        let frequency = match self.kind.selected() {
            1 => Frequency::Daily,
            2 => {
                interval = 1;
                Frequency::Weekly(WEEK[..5].iter().map(|(_, d)| *d).collect())
            }
            3 => Frequency::Weekly(self.selected_days()),
            4 => Frequency::MonthlyByDate,
            5 => Frequency::MonthlyByWeekday,
            6 => Frequency::Yearly,
            _ => return Ok(None),
        };
        if let Frequency::Weekly(days) = &frequency
            && !days.contains(&start.weekday())
        {
            return Err("The start date must fall on one of the repeat days");
        }
        let end = match self.ends.selected() {
            1 if self.until.date.get() < start => return Err("The repeat ends before the event starts"),
            1 => RepeatEnd::On(self.until.date.get()),
            2 => RepeatEnd::After(self.count.value() as u32),
            _ => RepeatEnd::Never,
        };
        Ok(Some(Repeat { frequency, interval, end }))
    }
}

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
    let repeat = RepeatPicker::new(day);
    let (ep, rp) = (end_picker.clone(), repeat.clone());
    let start_picker = Rc::new(DatePicker::new("Date", day, move |d| {
        // Keep the all-day end on or after the start.
        if ep.date.get() < d {
            ep.set(d);
        }
        rp.start_changed(d);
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

    // ---- reminders, starting from the last choice
    let saved = settings::load();
    let last = |minutes: Option<i64>, default| Some(minutes.unwrap_or(default)).filter(|m| *m >= 0);
    let notify_row = reminder_row("Phone notification", TIMED_REMINDERS, last(saved.calendar_notify_minutes, 10));
    let email_row = reminder_row("Email", TIMED_REMINDERS, last(saved.calendar_email_minutes, 60));
    let notify_day_row = reminder_row("Phone notification", ALL_DAY_REMINDERS, Some(15 * 60));
    let email_day_row = reminder_row("Email", ALL_DAY_REMINDERS, Some(15 * 60));
    let reminder_group = adw::PreferencesGroup::builder()
        .title("Reminders")
        .description("Phone notifications come from the Google Calendar app, signed in to this account")
        .build();
    for row in [&notify_row, &notify_day_row, &email_row, &email_day_row] {
        reminder_group.add(row);
    }
    notify_day_row.set_visible(false);
    email_day_row.set_visible(false);

    // ---- guests and more
    let guests_row = adw::EntryRow::builder().title("Invite guests (emails, separated by commas)").build();
    let meet_row = adw::SwitchRow::builder().title("Add Google Meet video call").build();
    let busy_row = combo("Show as", &["Busy", "Free"], 0);
    let guests_group = adw::PreferencesGroup::builder()
        .title("Guests")
        .description("Google emails an invitation to each guest")
        .build();
    guests_group.add(&guests_row);
    guests_group.add(&meet_row);
    guests_group.add(&busy_row);

    let (t, d, e) = (time_row.clone(), duration_row.clone(), end_picker.row.clone());
    let timed_rows = [notify_row.clone(), email_row.clone()];
    let day_rows = [notify_day_row.clone(), email_day_row.clone()];
    all_day.connect_active_notify(move |s| {
        t.set_visible(!s.is_active());
        d.set_visible(!s.is_active());
        e.set_visible(s.is_active());
        timed_rows.iter().for_each(|r| r.set_visible(!s.is_active()));
        day_rows.iter().for_each(|r| r.set_visible(s.is_active()));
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
    page.add(&repeat.group);
    page.add(&reminder_group);
    page.add(&guests_group);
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
        let repeat = match repeat.value(sp.date.get()) {
            Ok(r) => r,
            Err(message) => {
                t.add_toast(adw::Toast::new(message));
                return;
            }
        };
        let guests = match parse_guests(&guests_row.text()) {
            Ok(g) => g,
            Err(bad) => {
                let text = format!("“{bad}” isn't an email address");
                t.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
                return;
            }
        };
        let (notify_minutes, email_minutes) = if all_day.is_active() {
            (
                reminder_minutes(&notify_day_row, ALL_DAY_REMINDERS),
                reminder_minutes(&email_day_row, ALL_DAY_REMINDERS),
            )
        } else {
            let chosen = (
                reminder_minutes(&notify_row, TIMED_REMINDERS),
                reminder_minutes(&email_row, TIMED_REMINDERS),
            );
            let mut s = settings::load();
            s.calendar_notify_minutes = Some(chosen.0.unwrap_or(-1));
            s.calendar_email_minutes = Some(chosen.1.unwrap_or(-1));
            settings::save(&s);
            chosen
        };
        let buf = details.buffer();
        let event = Event {
            title,
            description: buf.text(&buf.start_iter(), &buf.end_iter(), false).to_string(),
            location: location_row.text().trim().to_string(),
            when,
            repeat,
            notify_minutes,
            email_minutes,
            guests,
            video_call: meet_row.is_active(),
            busy: busy_row.selected() == 0,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_guests() {
        assert_eq!(parse_guests(" a@x.com, b@y.org;").unwrap(), ["a@x.com", "b@y.org"]);
        assert!(parse_guests("").unwrap().is_empty());
        assert_eq!(parse_guests("a@x.com, bob"), Err("bob".to_string()));
    }
}
