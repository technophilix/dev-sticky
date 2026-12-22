//! Google Calendar: sign in with Google and create events in the primary calendar.
//!
//! Uses the OAuth flow for installed apps: the browser opens Google's sign-in
//! page, Google redirects to a one-off web server on 127.0.0.1, and the code it
//! carries is exchanged (with PKCE) for a refresh token, kept in the keychain.
//!
//! The OAuth client ("Desktop app" type, from Google Cloud Console) is built in:
//! set `DEVSTICKY_GOOGLE_CLIENT_ID` and `DEVSTICKY_GOOGLE_CLIENT_SECRET` when
//! building. For desktop apps Google does not treat the secret as confidential.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Datelike, NaiveDate, Weekday};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CLIENT_ID: Option<&str> = option_env!("DEVSTICKY_GOOGLE_CLIENT_ID");
const CLIENT_SECRET: Option<&str> = option_env!("DEVSTICKY_GOOGLE_CLIENT_SECRET");

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
const EVENTS_URL: &str = "https://www.googleapis.com/calendar/v3/calendars/primary/events";
/// Create/edit events only, plus the account's email to show who is signed in.
const SCOPES: &str = "openid email https://www.googleapis.com/auth/calendar.events";

const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events";
const MISSING_SCOPE: &str = "DevSticky wasn't given access to your calendar. \
Sign in again and tick the box that allows DevSticky to see and edit your calendar events";

const REFRESH_TOKEN_KEY: &str = "google-refresh-token";
const ACCOUNT_KEY: &str = "google-account";
/// How long to wait for the user to finish signing in, in the browser.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);

/// Short-lived access token, kept in memory only.
static ACCESS: Mutex<Option<(String, Instant)>> = Mutex::new(None);

pub fn is_configured() -> bool {
    CLIENT_ID.is_some_and(|s| !s.is_empty())
}

fn client() -> Result<(&'static str, &'static str)> {
    match (CLIENT_ID, CLIENT_SECRET) {
        (Some(id), secret) if !id.is_empty() => Ok((id, secret.unwrap_or(""))),
        _ => bail!("this build of DevSticky has no Google sign-in configured"),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Reads a JSON reply; `Err` carries Google's error text for non-2xx replies.
fn read_json(resp: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<(u16, Value)> {
    let mut resp = resp.context("couldn't reach Google. Are you online?")?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().context("reading Google's reply")?;
    Ok((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

fn google_error(status: u16, v: &Value) -> anyhow::Error {
    let msg = v["error"]["message"]
        .as_str()
        .or_else(|| v["error_description"].as_str())
        .or_else(|| v["error"].as_str())
        .unwrap_or("unknown error");
    anyhow!("Google: {msg} ({status})")
}

/// The signed-in account's email, if signed in. Blocking (keychain).
pub fn signed_in_account() -> Option<String> {
    crate::secrets::get(REFRESH_TOKEN_KEY)?;
    Some(crate::secrets::get(ACCOUNT_KEY).unwrap_or_else(|| "Google account".into()))
}

// ---------------------------------------------------------------- sign-in

/// A sign-in waiting for the browser to come back.
pub struct PendingSignIn {
    listener: TcpListener,
    redirect_uri: String,
    verifier: String,
    state: String,
    /// Open this in the browser.
    pub auth_url: String,
}

fn random_token() -> String {
    // Two v4 UUIDs: 244 random bits, as 64 characters PKCE accepts.
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Query parameters of a request target such as `/?code=…&state=…`.
fn query_params(target: &str) -> Vec<(String, String)> {
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// Starts listening for Google's redirect and builds the sign-in URL.
pub fn begin_sign_in() -> Result<PendingSignIn> {
    let (client_id, _) = client()?;
    let listener = TcpListener::bind("127.0.0.1:0").context("starting the sign-in helper")?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}");
    let verifier = random_token();
    let state = random_token();
    let auth_url = format!(
        "{AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}\
         &code_challenge={}&code_challenge_method=S256&state={}\
         &access_type=offline&prompt=consent",
        encode(client_id),
        encode(&redirect_uri),
        encode(SCOPES),
        pkce_challenge(&verifier),
        state,
    );
    Ok(PendingSignIn { listener, redirect_uri, verifier, state, auth_url })
}

fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>DevSticky</title></head>\
         <body style=\"font-family:system-ui,sans-serif;text-align:center;margin-top:4em\">\
         <h2>{message}</h2><p>You can close this tab and return to DevSticky.</p></body></html>"
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
}

impl PendingSignIn {
    /// Blocking: waits for the browser, then stores the tokens. Returns the account email.
    /// Gives up after a few minutes, or soon after `cancel` is set.
    pub fn finish(self, cancel: &AtomicBool) -> Result<String> {
        self.listener.set_nonblocking(true)?;
        let deadline = Instant::now() + SIGN_IN_TIMEOUT;
        let code = loop {
            if cancel.load(Ordering::Relaxed) {
                bail!("sign-in cancelled");
            }
            if Instant::now() > deadline {
                bail!("sign-in timed out");
            }
            let mut stream = match self.listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(150));
                    continue;
                }
                Err(e) => return Err(e).context("waiting for the browser"),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() {
                continue;
            }
            // "GET /?code=…&state=… HTTP/1.1"
            let target = line.split_whitespace().nth(1).unwrap_or("");
            let params = query_params(target);
            let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            if get("state").as_deref() != Some(self.state.as_str()) {
                // Not our redirect (e.g. a favicon request): keep waiting.
                respond(&mut stream, "404 Not Found", "Nothing here");
                continue;
            }
            if let Some(err) = get("error") {
                respond(&mut stream, "200 OK", "Sign-in was not completed");
                bail!(if err == "access_denied" { "access was not granted".to_string() } else { err });
            }
            match get("code") {
                Some(code) => {
                    respond(&mut stream, "200 OK", "Signed in to DevSticky ✓");
                    break code;
                }
                None => respond(&mut stream, "400 Bad Request", "Sign-in failed"),
            }
        };

        let (client_id, client_secret) = client()?;
        let (status, v) = read_json(agent().post(TOKEN_URL).send_form([
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code.as_str()),
            ("code_verifier", self.verifier.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("grant_type", "authorization_code"),
        ]))?;
        if !(200..300).contains(&status) {
            return Err(google_error(status, &v));
        }
        let refresh = v["refresh_token"].as_str().context("Google sent no refresh token")?;
        if !has_calendar_scope(&v) {
            // Signed in, but the calendar box on Google's consent screen was left unticked.
            let _ = agent().post(REVOKE_URL).send_form([("token", refresh)]);
            bail!("{MISSING_SCOPE}");
        }
        let account = v["id_token"].as_str().and_then(email_from_id_token).unwrap_or_default();
        crate::secrets::set(REFRESH_TOKEN_KEY, refresh)?;
        crate::secrets::set(ACCOUNT_KEY, &account)?;
        remember_access(&v);
        Ok(if account.is_empty() { "Google account".into() } else { account })
    }
}

/// Whether a token reply grants calendar access (`scope` lists what the user allowed).
fn has_calendar_scope(token_reply: &Value) -> bool {
    match token_reply["scope"].as_str() {
        Some(scopes) => scopes.split_whitespace().any(|s| s == CALENDAR_SCOPE),
        None => true, // not reported: assume granted, creating the event will tell
    }
}

/// The `email` claim of an OpenID id_token. Its signature isn't checked: it came
/// straight from Google over TLS and is only used as a display label.
fn email_from_id_token(jwt: &str) -> Option<String> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v["email"].as_str().map(str::to_string)
}

fn remember_access(token_reply: &Value) {
    if let Some(t) = token_reply["access_token"].as_str() {
        let secs = token_reply["expires_in"].as_u64().unwrap_or(3600);
        // Renew a minute early.
        let expires = Instant::now() + Duration::from_secs(secs.saturating_sub(60));
        *ACCESS.lock().unwrap() = Some((t.to_string(), expires));
    }
}

/// Blocking. Forgets the tokens and asks Google to revoke them.
pub fn sign_out() {
    if let Some(token) = crate::secrets::get(REFRESH_TOKEN_KEY) {
        let _ = agent().post(REVOKE_URL).send_form([("token", token.as_str())]);
    }
    crate::secrets::delete(REFRESH_TOKEN_KEY);
    crate::secrets::delete(ACCOUNT_KEY);
    *ACCESS.lock().unwrap() = None;
}

/// A valid access token, renewed with the refresh token when needed. Blocking.
fn access_token() -> Result<String> {
    if let Some((t, exp)) = ACCESS.lock().unwrap().clone()
        && Instant::now() < exp
    {
        return Ok(t);
    }
    let refresh = crate::secrets::get(REFRESH_TOKEN_KEY).context("not signed in to Google")?;
    let (client_id, client_secret) = client()?;
    let (status, v) = read_json(agent().post(TOKEN_URL).send_form([
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh.as_str()),
        ("grant_type", "refresh_token"),
    ]))?;
    if v["error"].as_str() == Some("invalid_grant") {
        // Revoked, expired (Testing-mode projects: after 7 days) or password changed.
        crate::secrets::delete(REFRESH_TOKEN_KEY);
        crate::secrets::delete(ACCOUNT_KEY);
        bail!("your Google sign-in has expired. Please sign in again");
    }
    if !(200..300).contains(&status) {
        return Err(google_error(status, &v));
    }
    remember_access(&v);
    v["access_token"].as_str().map(str::to_string).context("Google sent no access token")
}

// ---------------------------------------------------------------- events

#[derive(Debug, Clone)]
pub enum When {
    /// All-day event on these dates, `end` inclusive.
    AllDay { start: chrono::NaiveDate, end: chrono::NaiveDate },
    Timed { start: chrono::DateTime<chrono::Local>, end: chrono::DateTime<chrono::Local> },
}

#[derive(Debug, Clone)]
pub struct Event {
    pub title: String,
    pub description: String,
    pub location: String,
    pub when: When,
    pub repeat: Option<Repeat>,
    /// Minutes before the start for a notification in Google Calendar (phone and web).
    pub notify_minutes: Option<i64>,
    /// Minutes before the start for an email reminder.
    pub email_minutes: Option<i64>,
    /// Email addresses; Google emails them an invitation.
    pub guests: Vec<String>,
    pub video_call: bool,
    /// Show as busy (or free) to people who can see the calendar.
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Frequency {
    Daily,
    /// On these days of the week.
    Weekly(Vec<Weekday>),
    /// On the start date's day of the month.
    MonthlyByDate,
    /// On the start date's weekday, e.g. the 2nd Tuesday.
    MonthlyByWeekday,
    Yearly,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RepeatEnd {
    Never,
    /// Last day it may happen on.
    On(NaiveDate),
    /// Number of times, the first included.
    After(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Repeat {
    pub frequency: Frequency,
    /// Every `interval` days, weeks, months or years.
    pub interval: u32,
    pub end: RepeatEnd,
}

/// Which weekday of its month `d` is: 1 to 4, or -1 (the last) for a 5th one,
/// which many months don't have.
pub fn week_of_month(d: NaiveDate) -> i32 {
    match (d.day() - 1) / 7 + 1 {
        5 => -1,
        n => n as i32,
    }
}

fn weekday_code(d: Weekday) -> &'static str {
    ["MO", "TU", "WE", "TH", "FR", "SA", "SU"][d.num_days_from_monday() as usize]
}

/// The iCalendar (RFC 5545) rule for `r`.
fn rrule(r: &Repeat, when: &When) -> String {
    let start = match when {
        When::AllDay { start, .. } => *start,
        When::Timed { start, .. } => start.date_naive(),
    };
    let mut rule = String::from("RRULE:");
    rule += &match &r.frequency {
        Frequency::Daily => "FREQ=DAILY".to_string(),
        Frequency::Weekly(days) => {
            let days: Vec<_> = days.iter().map(|d| weekday_code(*d)).collect();
            format!("FREQ=WEEKLY;BYDAY={}", days.join(","))
        }
        Frequency::MonthlyByDate => "FREQ=MONTHLY".to_string(),
        Frequency::MonthlyByWeekday => {
            format!("FREQ=MONTHLY;BYDAY={}{}", week_of_month(start), weekday_code(start.weekday()))
        }
        Frequency::Yearly => "FREQ=YEARLY".to_string(),
    };
    if r.interval > 1 {
        rule += &format!(";INTERVAL={}", r.interval);
    }
    match (&r.end, when) {
        (RepeatEnd::Never, _) => {}
        (RepeatEnd::After(n), _) => rule += &format!(";COUNT={n}"),
        (RepeatEnd::On(d), When::AllDay { .. }) => rule += &format!(";UNTIL={}", d.format("%Y%m%d")),
        (RepeatEnd::On(d), When::Timed { start, .. }) => {
            // UNTIL must be in UTC here. The start time on the last day is included.
            let last = d.and_time(start.time()).and_local_timezone(chrono::Local);
            let last = last.latest().map_or_else(
                || d.and_time(start.time()).and_utc(),
                |t| t.with_timezone(&chrono::Utc),
            );
            rule += &format!(";UNTIL={}", last.format("%Y%m%dT%H%M%SZ"));
        }
    }
    rule
}

/// `time_zone` is an IANA name such as "Asia/Kolkata".
fn event_json(e: &Event, time_zone: Option<&str>) -> Value {
    let (mut start, mut end) = match &e.when {
        When::AllDay { start, end } => (
            json!({ "date": start.format("%Y-%m-%d").to_string() }),
            // Google's end date is exclusive.
            json!({ "date": (*end + chrono::Days::new(1)).format("%Y-%m-%d").to_string() }),
        ),
        When::Timed { start, end } => (
            json!({ "dateTime": start.to_rfc3339() }),
            json!({ "dateTime": end.to_rfc3339() }),
        ),
    };
    if let (When::Timed { .. }, Some(tz)) = (&e.when, time_zone) {
        // Repeating events need it, to stay at the same local time across clock changes.
        start["timeZone"] = json!(tz);
        end["timeZone"] = json!(tz);
    }
    let reminders: Vec<Value> = [("popup", e.notify_minutes), ("email", e.email_minutes)]
        .into_iter()
        .filter_map(|(method, minutes)| Some(json!({ "method": method, "minutes": minutes? })))
        .collect();
    let mut v = json!({
        "summary": e.title,
        "start": start,
        "end": end,
        "reminders": { "useDefault": false, "overrides": reminders },
        "transparency": if e.busy { "opaque" } else { "transparent" },
    });
    if let Some(r) = &e.repeat {
        v["recurrence"] = json!([rrule(r, &e.when)]);
    }
    if !e.guests.is_empty() {
        v["attendees"] = e.guests.iter().map(|g| json!({ "email": g })).collect();
    }
    if e.video_call {
        v["conferenceData"] = json!({ "createRequest": {
            "requestId": uuid::Uuid::new_v4().to_string(),
            "conferenceSolutionKey": { "type": "hangoutsMeet" },
        }});
    }
    if !e.description.trim().is_empty() {
        v["description"] = json!(e.description);
    }
    if !e.location.trim().is_empty() {
        v["location"] = json!(e.location);
    }
    v
}

/// Blocking. Creates the event in the primary calendar; returns its web link.
pub fn create_event(e: &Event) -> Result<String> {
    let time_zone = iana_time_zone::get_timezone().ok();
    if time_zone.is_none() && e.repeat.is_some() && matches!(e.when, When::Timed { .. }) {
        bail!("couldn't find this computer's time zone, which repeating events need");
    }
    let token = access_token()?;
    let (status, v) = read_json(
        agent()
            .post(EVENTS_URL)
            .query("conferenceDataVersion", "1")
            .query("sendUpdates", "all")
            .header("Authorization", &format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .send(event_json(e, time_zone.as_deref()).to_string()),
    )?;
    if status == 401 {
        *ACCESS.lock().unwrap() = None;
    }
    let reason = v["error"]["errors"][0]["reason"].as_str().unwrap_or("");
    let message = v["error"]["message"].as_str().unwrap_or("");
    if status == 403 && (reason == "insufficientPermissions" || message.contains("insufficient authentication scopes")) {
        // An older sign-in without calendar access: forget it so Sign In shows again.
        sign_out();
        bail!("{MISSING_SCOPE}");
    }
    if status == 403 && (reason == "accessNotConfigured" || message.contains("has not been used in project")) {
        bail!("the Google Calendar API isn't enabled in the Google Cloud project (APIs & Services → Library)");
    }
    if !(200..300).contains(&status) {
        return Err(google_error(status, &v));
    }
    Ok(v["htmlLink"].as_str().unwrap_or("https://calendar.google.com").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, TimeZone};

    fn event(when: When) -> Event {
        Event {
            title: "T".into(),
            description: String::new(),
            location: String::new(),
            when,
            repeat: None,
            notify_minutes: None,
            email_minutes: None,
            guests: vec![],
            video_call: false,
            busy: true,
        }
    }

    fn timed() -> When {
        // Tuesday
        let start = Local.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap();
        When::Timed { start, end: start + chrono::Duration::hours(1) }
    }

    #[test]
    fn pkce_matches_rfc7636_example() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn parses_redirect_query() {
        let p = query_params("/?state=abc&code=4%2F0Ab_x+y&scope=email%20openid");
        assert_eq!(p[0], ("state".into(), "abc".into()));
        assert_eq!(p[1], ("code".into(), "4/0Ab_x y".into()));
        assert_eq!(p[2], ("scope".into(), "email openid".into()));
        assert_eq!(decode("100%"), "100%");
        assert_eq!(encode("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn reads_email_from_id_token() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"email":"me@example.com"}"#);
        assert_eq!(email_from_id_token(&format!("x.{payload}.y")).as_deref(), Some("me@example.com"));
        assert_eq!(email_from_id_token("garbage"), None);
    }

    #[test]
    fn checks_granted_scopes() {
        assert!(has_calendar_scope(&json!({"scope": "openid https://www.googleapis.com/auth/calendar.events email"})));
        assert!(!has_calendar_scope(&json!({"scope": "openid https://www.googleapis.com/auth/userinfo.email"})));
        assert!(has_calendar_scope(&json!({})));
    }

    #[test]
    fn all_day_end_is_exclusive() {
        let d = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
        let v = event_json(&event(When::AllDay { start: d(20), end: d(21) }), Some("Asia/Kolkata"));
        assert!(v["start"].get("timeZone").is_none());
        assert_eq!(v["start"]["date"], "2026-12-20");
        assert_eq!(v["end"]["date"], "2026-12-22");
        assert!(v.get("description").is_none());
    }

    #[test]
    fn builds_repeat_rules() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let all_day = When::AllDay { start: day, end: day };
        let rule = |frequency, interval, end, when: &When| rrule(&Repeat { frequency, interval, end }, when);
        assert_eq!(rule(Frequency::Daily, 1, RepeatEnd::Never, &timed()), "RRULE:FREQ=DAILY");
        assert_eq!(
            rule(Frequency::Weekly(vec![Weekday::Tue, Weekday::Fri]), 2, RepeatEnd::After(5), &timed()),
            "RRULE:FREQ=WEEKLY;BYDAY=TU,FR;INTERVAL=2;COUNT=5"
        );
        assert_eq!(
            rule(Frequency::MonthlyByWeekday, 1, RepeatEnd::On(day), &all_day),
            "RRULE:FREQ=MONTHLY;BYDAY=4TU;UNTIL=20261222"
        );
        let utc = Local.with_ymd_and_hms(2026, 12, 31, 10, 0, 0).unwrap().with_timezone(&chrono::Utc);
        assert_eq!(
            rule(Frequency::Yearly, 1, RepeatEnd::On(NaiveDate::from_ymd_opt(2026, 12, 31).unwrap()), &timed()),
            format!("RRULE:FREQ=YEARLY;UNTIL={}", utc.format("%Y%m%dT%H%M%SZ"))
        );
        assert_eq!(week_of_month(NaiveDate::from_ymd_opt(2026, 12, 29).unwrap()), -1);
        assert_eq!(week_of_month(NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()), 1);
    }

    #[test]
    fn sends_reminders_guests_and_meet() {
        let plain = event_json(&event(timed()), None);
        assert_eq!(plain["reminders"], json!({"useDefault": false, "overrides": []}));
        for key in ["recurrence", "attendees", "conferenceData"] {
            assert!(plain.get(key).is_none());
        }
        let mut e = event(timed());
        e.notify_minutes = Some(10);
        e.email_minutes = Some(60);
        e.guests = vec!["a@example.com".into()];
        e.video_call = true;
        e.busy = false;
        let v = event_json(&e, Some("Asia/Kolkata"));
        assert_eq!(
            v["reminders"]["overrides"],
            json!([{"method": "popup", "minutes": 10}, {"method": "email", "minutes": 60}])
        );
        assert_eq!(v["start"]["timeZone"], "Asia/Kolkata");
        assert_eq!(v["attendees"], json!([{"email": "a@example.com"}]));
        assert_eq!(v["conferenceData"]["createRequest"]["conferenceSolutionKey"]["type"], "hangoutsMeet");
        assert_eq!(v["transparency"], "transparent");
    }
}
