//! Builds the Google OAuth client into the app for "Add to Google Calendar…".
//!
//! Taken from the environment variables DEVSTICKY_GOOGLE_CLIENT_ID and
//! DEVSTICKY_GOOGLE_CLIENT_SECRET (used by CI), or else from the git-ignored file
//! `google-oauth.env` next to Cargo.toml, with lines like `KEY=value`.
//! Without either, the app builds with Google sign-in turned off.

const KEYS: [&str; 2] = ["DEVSTICKY_GOOGLE_CLIENT_ID", "DEVSTICKY_GOOGLE_CLIENT_SECRET"];

fn main() {
    println!("cargo:rerun-if-changed=google-oauth.env");
    for key in KEYS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let Ok(file) = std::fs::read_to_string("google-oauth.env") else { return };
    for line in file.lines() {
        let Some((k, v)) = line.trim().split_once('=') else { continue };
        let (k, v) = (k.trim().trim_start_matches("export ").trim(), v.trim().trim_matches('"'));
        // A variable set in the environment wins over the file.
        if KEYS.contains(&k) && std::env::var_os(k).is_none() && !v.is_empty() {
            println!("cargo:rustc-env={k}={v}");
        }
    }
}
