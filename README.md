# DevSticky

Sticky notes for developers on Linux and macOS, built with Rust, GTK4 and libadwaita.

- Markdown notes with syntax-highlighted code blocks and a copy button on each
- Tags and fast full-text search (`docker`, `#bug`, `auth #backend`)
- Lazily loaded list that stays fast with thousands of notes
- To-do lists: tick checkboxes right in the preview, progress shown in the list
- Right-click a note in the list to edit or delete it
- Note colors, pinning, autosave
- Top-bar icon: click to open a quick search panel, click again (or Esc) to hide
- Fully offline. Move notes between machines with Export / Import (main menu)
- **Rephraser…** (main menu or top-bar menu, Ctrl/⌘+R): turns your text into polished **Formal** or
  **Academic** English using a free AI model with your own API key
- **Add to Google Calendar…** (main menu or top-bar menu): sign in with Google once, then add events
- **Check for Updates…** (main menu or top-bar menu) looks up the latest GitHub release
- DevSticky only goes online when you use one of these three features

Notes are stored in `~/.local/share/devsticky/notes.db` (SQLite).

## Export & import

**Export Notes…** writes every note to a JSON file (`devsticky-YYYY-MM-DD.json`).
**Import Notes…** merges such a file into your notes:

- notes you don't have yet are added
- notes edited more recently in the file replace your copy
- your newer edits are kept, and nothing is ever removed
- a note you deleted stays deleted, unless the file has an edit made after the deletion

Importing the same file twice is harmless.

## Rephraser

Main menu → **Rephraser…**. Paste text, pick **Formal** (emails, letters, reports) or
**Academic** (papers, theses), and click **Convert** (Ctrl/⌘+Enter). Grammar is fixed and
the meaning, facts and formatting are kept.

It needs an API key from an AI service with a free tier; the gear button opens its settings:

| Service | Suggested model | Free key |
|---|---|---|
| **Google Gemini** (recommended) | `gemini-3.5-flash-lite` | https://aistudio.google.com/app/apikey |
| Groq | `llama-3.3-70b-versatile` | https://console.groq.com/keys |
| OpenRouter | `meta-llama/llama-3.3-70b-instruct:free` | https://openrouter.ai/settings/keys |

The model list (button next to Model) is fetched live from the service, best first. When
a service retires the chosen model, DevSticky switches to its best current one by itself.
Your text is sent to the chosen service only when you click Convert.

## Add to Google Calendar

Main menu → **Add to Google Calendar…**, click **Sign In** once (your browser opens Google's
sign-in page), then fill in title, date, time and duration. You can also set:

- **Repeat:** daily, weekdays, chosen days of the week, monthly or yearly, with an optional end
- **Reminders:** a phone notification and an email. Phone notifications need the Google Calendar
  app on your phone, signed in to the same account with notifications allowed
- **Guests** (Google emails them an invitation), a **Google Meet** link, and busy/free

DevSticky uses its calendar permission only to add events; it never reads your email or other data.

API keys and the Google sign-in are kept in the system keychain (macOS Keychain; GNOME
Keyring / KWallet on Linux). On a Linux desktop without a keyring they are kept in
`~/.local/share/devsticky/secrets.json`, readable only by you.

### Setting up Google sign-in (for whoever builds DevSticky)

1. In [Google Cloud Console](https://console.cloud.google.com/) create a project and enable
   the **Google Calendar API**.
2. **Google Auth Platform → Branding**: app name, support email. **Audience**: External.
   **Data access**: add the scope `.../auth/calendar.events`.
3. **Clients → Create client → Desktop app**. Note the client ID and client secret.
4. Give them to the build in either of these ways (both are read when compiling):
   - **Local builds:** create `google-oauth.env` next to `Cargo.toml` (git-ignored):

     ```sh
     DEVSTICKY_GOOGLE_CLIENT_ID=….apps.googleusercontent.com
     DEVSTICKY_GOOGLE_CLIENT_SECRET=…
     ```

     Then `cargo run`, `./scripts/install.sh` and the packaging scripts pick them up.
   - **GitHub releases:** add both as repository secrets
     (Settings → Secrets and variables → Actions) with the same names.

While the project's publishing status is **Testing**, only the test users you list can sign
in and they must sign in again every 7 days. To open it to everyone, publish the app and
submit it for Google's verification (`calendar.events` is a sensitive scope); until verified,
users see an "unverified app" warning.

## Install

Download the package for your distro from the Releases page, then:

| Distro | Command |
|---|---|
| Debian 13+, Ubuntu 24.04+, Mint 22+, Pop!_OS | `sudo apt install ./devsticky_0.1.0-1_amd64.deb` |
| Fedora 41+ | `sudo dnf install ./devsticky-0.1.0-1.x86_64.rpm` |

Older releases (e.g. Debian 12, Ubuntu 22.04) ship GTK/libadwaita versions that are too old.

**macOS 15+ (Apple Silicon):** open `DevSticky-<version>-arm64.dmg` and drag DevSticky
into Applications. The app is not notarized by Apple, so the first time,
right-click it and choose **Open** (or run
`xattr -dr com.apple.quarantine /Applications/DevSticky.app`). DevSticky lives in
the menu bar and has no Dock icon.

## Build from source

```sh
sudo apt install libgtk-4-dev libadwaita-1-dev libgtksourceview-5-dev build-essential pkg-config
# Fedora: sudo dnf install gcc gtk4-devel libadwaita-devel gtksourceview5-devel

# macOS:  brew install gtk4 libadwaita gtksourceview5 adwaita-icon-theme pkg-config

cargo run --release        # just try it
./scripts/install.sh       # install for your user into ~/.local (no sudo)
./scripts/package.sh       # build .deb and .rpm into dist/
./scripts/package-macos.sh # macOS: build DevSticky.app and a .dmg into dist/
                           #   (also needs: brew install librsvg dylibbundler)
```

## Uninstall

```sh
./scripts/uninstall.sh           # remove DevSticky, keep your notes
./scripts/uninstall.sh --purge   # also delete your notes
```

This removes the `~/.local` install, the "Start at Login" entry, and the
`.deb`/`.rpm` package if one is installed (asks for your sudo password).
On macOS it removes `DevSticky.app` from Applications, the Start at Login item,
and DevSticky's caches and settings. Notes are in `~/.local/share/devsticky` on
macOS too, and `--purge` deletes them.
Installed from a package? `sudo apt remove devsticky` or `sudo dnf remove devsticky`
also works, but leaves the Start at Login entry and your notes in
`~/.local/share/devsticky`.

Pushing a tag like `v0.1.0` to GitHub builds both packages on Ubuntu 24.04 and
Fedora 41 and attaches them to a GitHub Release (`.github/workflows/release.yml`).

To publish a release, run `./scripts/release.sh` on `master`. It asks for a commit
message, the new version and release notes, runs the tests, updates the version files,
commits, tags, pushes, and follows the GitHub build until the release is out.
`./scripts/release.sh --dry-run` shows the plan without changing anything.

The top-bar icon uses the StatusNotifierItem protocol: it works out of the box on
Ubuntu (AppIndicator extension), KDE, XFCE, Cinnamon and waybar. On stock GNOME,
install the "AppIndicator and KStatusNotifierItem Support" extension. Without a
tray, DevSticky runs as a normal window app.

On macOS the icon sits in the menu bar: left click opens the quick panel,
right click shows the menu. Shortcuts use ⌘ instead of Ctrl, and Start at Login
adds a LaunchAgent in `~/Library/LaunchAgents`.

### Command line

| Command | Effect |
|---|---|
| `devsticky` | Show the notes panel (starts the app if needed) |
| `devsticky --new-note` | Create a note (also in the launcher's right-click menu) |
| `devsticky --new-todo` | Create a to-do list |
| `devsticky --background` | Start with only the top-bar icon (used by Start at Login) |

Tip: bind `devsticky` to a keyboard shortcut in GNOME Settings → Keyboard →
Custom Shortcuts (for example Super+Shift+N) to pop up the panel from anywhere.

## Shortcuts

| Keys | Action |
|---|---|
| Ctrl+N | New note |
| Ctrl+Shift+N | New to-do list |
| Ctrl+T | Add a checkbox to the line, or tick / untick it |
| Enter in a list | Continue the list (empty item ends it) |
| Ctrl+F / start typing | Search (list window) |
| Enter in search | Open first result |
| ↓ in search | Move into the results |
| Esc | Clear search, then hide the panel |
| Ctrl+E | Toggle edit / preview |
| Ctrl+Shift+C | Copy whole note |
| Ctrl+L | Show notes list |
| Ctrl+W | Close window |
| Ctrl+Q | Quit |

## License

MIT, see [LICENSE](LICENSE).

## Roadmap

1. ✅ Local notes, Markdown, code blocks, tags, search
2. ✅ Top-bar (tray) icon with a quick search panel
3. ✅ Offline export / import
4. ✅ .deb and .rpm packages
5. Flatpak (Flathub)
